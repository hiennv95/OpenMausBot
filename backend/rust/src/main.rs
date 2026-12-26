mod banner_check;
mod botmrr;
mod claude_hook;
mod community_catalog;
#[cfg(all(unix, feature = "companion-direct"))]
mod companion_host;
mod desktop;
mod environment;
mod protocol;
mod seats;
#[cfg(unix)]
mod standalone_sessions;
mod stop_line;
mod time_zone;
#[cfg(any(unix, feature = "contract-fixture"))]
mod workspace;

use std::io;
use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::net::TcpListener;

const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(8);

fn main() -> io::Result<()> {
    #[cfg(unix)]
    {
        use omb_backend::mcp_oauth::sealed;
        let sign_in_key = std::env::var_os(sealed::KEY_ENV);
        if sign_in_key.is_some() {
            // SAFETY: first statement of `main`, before the Tokio runtime or any other thread exists, so nothing reads
            // or writes the environment concurrently. Security invariant: no child this backend starts inherits the key.
            unsafe { std::env::remove_var(sealed::KEY_ENV) };
        }
        sealed::keep_at_start(sign_in_key.as_deref());
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(serve())
}

async fn serve() -> io::Result<()> {
    #[cfg(unix)]
    let delegation = take_lease_delegation();
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("claude-hook")) {
        claude_hook::run().await;
        // The hook must also exit when the engine leaves a stdio pipe open.
        std::process::exit(0);
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sqlite-version")) {
        return print_sqlite_version();
    }
    #[cfg(unix)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sentinel")) {
        std::process::exit(omb_backend::sentinel::run_cli(
            &std::env::args().skip(2).collect::<Vec<_>>(),
        ));
    }
    if let Some(server) = mcp_server_argument() {
        return tokio::task::spawn_blocking(move || serve_mcp(server))
            .await
            .map_err(io::Error::other)?;
    }
    for setting in [
        "OMB_ADMIN_URL",
        "OMB_ADMIN_WORKSPACE",
        "OMB_ADMIN_MEMBERSHIP",
    ] {
        if std::env::var_os(setting).is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("{setting} requires a hosted workspace authority"),
            ));
        }
    }
    let signal = shutdown_signal()?;
    let (running, mut stopping) = tokio::sync::watch::channel(());
    let port = std::env::var("OMB_PORT")
        .unwrap_or_else(|_| "0".into())
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid OMB_PORT"))?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    let address = listener.local_addr()?;
    #[cfg(feature = "contract-fixture")]
    let mode = workspace::Mode::from_env()?;
    #[cfg(feature = "contract-fixture")]
    let read_parent = !matches!(mode, Some(workspace::Mode::Replay(_)));
    #[cfg(all(feature = "contract-fixture", unix))]
    let workspace_installs = matches!(mode, Some(workspace::Mode::TaskWrites(_)));
    #[cfg(not(all(feature = "contract-fixture", unix)))]
    let workspace_installs = false;
    #[cfg(not(feature = "contract-fixture"))]
    let read_parent = true;
    let desktop = desktop::Desktop::from_env(address.port(), read_parent)?.map(std::sync::Arc::new);
    #[cfg(unix)]
    let harness_link = workspace::HarnessLink {
        capabilities: std::sync::Arc::default(),
        url: format!("http://127.0.0.1:{}", address.port()),
    };
    #[cfg(feature = "contract-fixture")]
    let fixture_routes = mode
        .map(|mode| {
            let owner = desktop.clone().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "fixture requires desktop authorization",
                )
            })?;
            workspace::router(owner, mode, stopping.clone())
        })
        .transpose()?;
    #[cfg(feature = "contract-fixture")]
    let owns_workspace = fixture_routes.is_none();
    #[cfg(not(feature = "contract-fixture"))]
    let owns_workspace = true;
    #[cfg(unix)]
    let workspace_lease = match (owns_workspace, &desktop, std::env::var_os("OMB_DATA_DIR")) {
        (true, Some(_), Some(directory)) => {
            let directory = std::path::Path::new(&directory);
            let lease = match delegation.as_deref() {
                Some(capability) => {
                    omb_backend::workspace_lease::WorkspaceLease::acquire_delegated(
                        directory, capability,
                    )?
                }
                None => omb_backend::workspace_lease::WorkspaceLease::acquire(directory)?,
            };
            Some(std::sync::Arc::new(tokio::sync::Mutex::new(lease)))
        }
        _ => None,
    };
    #[cfg(unix)]
    let restore_at_start = match &workspace_lease {
        Some(lease) => {
            let directory = lease.lock().await.configured_directory().to_owned();
            if directory.join(".backups").exists() {
                omb_backend::workspace_backup::start_pending(
                    &directory,
                    &omb_backend::workspace_backup::ApplyOptions::default(),
                    &|line| eprintln!("{line}"),
                )
                .map_err(|error| io::Error::other(error.to_string()))?
            } else {
                serde_json::json!({"restored": false})
            }
        }
        None => serde_json::json!({"restored": false}),
    };
    #[cfg(unix)]
    let workspace_installs = workspace_installs || workspace_lease.is_some();
    let router = protocol::router(
        desktop.clone(),
        std::env::var_os("OMB_STATIC_DIR").map(Into::into),
        std::env::var_os("OMB_COMMUNITY_CATALOG")
            .as_deref()
            .map(std::path::Path::new),
        workspace_installs,
    )?;
    #[cfg(feature = "contract-fixture")]
    let router = if let Some(routes) = fixture_routes {
        router.merge(routes)
    } else {
        router
    };
    #[cfg(unix)]
    let logins = std::sync::Arc::new(workspace::provider_startup::CodexLogins::default());
    #[cfg(unix)]
    let mut maintenance = None;
    #[cfg(unix)]
    let (router, workspace_events) = match (&desktop, &workspace_lease) {
        (Some(owner), Some(lease)) => {
            let (routes, workspace_events) = workspace::owned_reads(
                owner.clone(),
                lease.clone(),
                stopping.clone(),
                logins.clone(),
                harness_link.clone(),
            )
            .await?;
            let directory = lease.lock().await.configured_directory().to_owned();
            let hold =
                workspace::maintenance::Maintenance::new(workspace_events.clone(), lease.clone());
            maintenance = Some(hold.clone());
            let backups =
                workspace::backup_routes::router(owner.clone(), hold, directory, restore_at_start);
            (router.merge(routes).merge(backups), workspace_events)
        }
        _ => (router, None),
    };
    #[cfg(unix)]
    let harness = {
        let workspace = workspace_events.as_ref().map(std::sync::Arc::downgrade);
        omb_backend::harness_mcp::Harness::with_capabilities(
            harness_link.capabilities.clone(),
            move |id| {
                workspace
                    .as_ref()
                    .and_then(std::sync::Weak::upgrade)
                    .is_some_and(|workspace| workspace.has_bot(id))
            },
        )
    };
    #[cfg(all(unix, feature = "companion-direct"))]
    let mut wired_routes = axum::Router::new();
    #[cfg(unix)]
    let harness = match (&workspace_lease, &workspace_events, &desktop) {
        (Some(lease), Some(events), Some(owner)) => {
            let directory = lease.lock().await.directory().to_owned();
            #[cfg(all(unix, feature = "companion-direct"))]
            let files =
                std::sync::Arc::new(omb_backend::memory::MemoryFiles::new(directory.clone()));
            #[cfg(all(unix, feature = "companion-direct"))]
            let memory = std::sync::Arc::new(workspace::wired::WorkspaceMemory::new(
                std::sync::Arc::downgrade(events),
                directory.clone(),
                files.clone(),
            ));
            #[cfg(all(unix, feature = "companion-direct"))]
            let skills = workspace::wired::WorkspaceSkills {
                workspace: std::sync::Arc::downgrade(events),
                directory: directory.clone(),
            };
            #[cfg(all(unix, feature = "companion-direct"))]
            let burgers =
                std::sync::Arc::new(workspace::wired::WorkspaceBurgers::new(skills.clone()));
            #[cfg(all(unix, feature = "companion-direct"))]
            {
                wired_routes = wired_routes
                    .merge(workspace::wired::memory_router(
                        owner.clone(),
                        memory.clone(),
                        events.memory_journal(&directory),
                    ))
                    .merge(workspace::wired::skills_router(
                        owner.clone(),
                        skills.clone(),
                    ))
                    .merge(workspace::wired::burgers_router(
                        owner.clone(),
                        burgers.clone(),
                    ))
                    .merge(workspace::wired::media_router(owner.clone(), lease.clone()));
            }
            #[cfg(all(unix, feature = "companion-direct"))]
            {
                let sweeping = skills.clone();
                if tokio::task::spawn_blocking(move || workspace::wired::startup_sweeps(&sweeping))
                    .await
                    .is_err()
                {
                    eprintln!("[skills-library] the start-up sweep stopped unexpectedly");
                }
            }
            #[cfg(not(feature = "companion-direct"))]
            let _ = owner;
            let harness = harness
                .with_roster(workspace::harness_roster::WorkspaceRoster {
                    workspace: std::sync::Arc::downgrade(events),
                    directory: directory.clone(),
                })
                .with_history(workspace::harness_history::WorkspaceHistory {
                    workspace: std::sync::Arc::downgrade(events),
                    directory,
                    #[cfg(all(unix, feature = "companion-direct"))]
                    memory: std::sync::Arc::new(workspace::wired::MemoryIndexing::new(files)),
                })
                .with_handoffs(workspace::harness_handoffs::WorkspaceHandoffs {
                    workspace: std::sync::Arc::downgrade(events),
                })
                .with_attach(workspace::harness_handoffs::WorkspaceHandoffs {
                    workspace: std::sync::Arc::downgrade(events),
                })
                .with_threads(workspace::harness_threads::WorkspaceThreads {
                    workspace: std::sync::Arc::downgrade(events),
                });
            #[cfg(all(unix, feature = "companion-direct"))]
            let harness = harness
                .with_memory(workspace::wired::SharedMemory(memory))
                .with_skills(workspace::wired::SharedSkillTools(std::sync::Arc::new(
                    workspace::wired::SkillTools::new(skills),
                )))
                .with_burgers(workspace::wired::SharedBurgers(burgers));
            harness
        }
        _ => harness,
    };
    #[cfg(all(unix, feature = "data", not(feature = "companion-direct")))]
    let harness = match &workspace_lease {
        Some(lease) => harness.with_data(std::sync::Arc::new(
            omb_backend::data::tools::DataService::new(
                lease.lock().await.directory().to_owned(),
                |name| std::env::var(name).ok(),
            ),
        )),
        None => harness,
    };
    #[cfg(all(unix, feature = "data", feature = "companion-direct"))]
    let harness = match &workspace_lease {
        Some(lease) => {
            let directory = lease.lock().await.directory().to_owned();
            let service = omb_backend::data::tools::DataService::new(directory.clone(), |name| {
                std::env::var(name).ok()
            });
            match (&workspace_events, &desktop) {
                (Some(events), Some(owner)) => {
                    let skills = workspace::wired::WorkspaceSkills {
                        workspace: std::sync::Arc::downgrade(events),
                        directory,
                    };
                    let roots = skills.clone();
                    let stream = std::sync::Arc::downgrade(events);
                    let service = std::sync::Arc::new(
                        service
                            .with_export_roots(move |bot| {
                                workspace::wired::export_roots(&roots, bot)
                            })
                            .with_broadcast(move |frame| {
                                workspace::wired::publish_sheet(&stream, frame)
                            }),
                    );
                    drop(service.spawn_idle_closer());
                    let releasing = service.clone();
                    workspace::backup_routes::release_data_before_backup(move || {
                        releasing.release();
                    });
                    let closing = service.clone();
                    let _ = events.set_before_bot_files_removed(move |bot| {
                        let _ = closing.delete_bot(bot);
                    });
                    wired_routes = wired_routes.merge(workspace::wired::data_router(
                        owner.clone(),
                        service.clone(),
                        std::sync::Arc::downgrade(events),
                    ));
                    let files = skills.clone();
                    harness
                        .with_data(service)
                        .with_data_file(move |turn, path| files.data_file(turn, path))
                        .with_data_shown(move |turn, card| {
                            workspace::wired::post_shown(&skills, turn, card);
                        })
                }
                _ => harness.with_data(std::sync::Arc::new(service)),
            }
        }
        None => harness,
    };
    #[cfg(not(unix))]
    let harness = omb_backend::harness_mcp::Harness::new(|_| false);
    let router = router.merge(omb_backend::harness_mcp::router(std::sync::Arc::new(
        harness,
    )));
    #[cfg(all(unix, feature = "companion-direct"))]
    let router = router.merge(wired_routes);
    #[cfg(unix)]
    let router = match (&desktop, &maintenance) {
        (Some(owner), Some(hold)) => router.layer(axum::middleware::from_fn_with_state(
            workspace::maintenance::Closed {
                maintenance: hold.clone(),
                desktop: owner.clone(),
            },
            workspace::maintenance::closed,
        )),
        _ => router,
    };
    #[cfg(unix)]
    let router = match (&desktop, &workspace_lease) {
        (Some(owner), Some(lease)) => {
            let root = lease.lock().await.open_root()?;
            router.layer(axum::middleware::from_fn_with_state(
                workspace::Gate {
                    freeze: std::sync::Arc::new(workspace::Freeze::open(root)),
                    desktop: owner.clone(),
                },
                workspace::frozen_gate,
            ))
        }
        _ => router,
    };
    #[cfg(unix)]
    let router = match &desktop {
        Some(owner) => router.layer(axum::middleware::from_fn_with_state(
            owner.clone(),
            workspace::link_guard,
        )),
        None => router,
    };
    let router = router.layer(axum::middleware::from_fn(protocol::private_json));
    let router = router.layer(axum::middleware::from_fn(protocol::read_on));
    #[cfg(all(unix, feature = "companion-direct"))]
    let (router, lan) = companion_host::attach(router, desktop, address, stopping.clone()).await?;
    tokio::pin!(signal);
    #[cfg(unix)]
    if let Some(lease) = &workspace_lease {
        let lists = workspace::provider_startup::run_before_listening(
            lease,
            &stopping,
            workspace_events.as_deref(),
        );
        tokio::select! {
            biased;
            _ = &mut signal => return Ok(()),
            () = lists => {}
        }
    }
    #[cfg(unix)]
    let listening = workspace_events.clone();
    #[cfg(unix)]
    let provider_refresh = workspace_lease.as_ref().map(|lease| {
        tokio::spawn(workspace::provider_startup::run(
            lease.clone(),
            stopping.clone(),
            logins,
            workspace_events,
        ))
    });
    println!("openmausbot server on http://{address}");
    #[cfg(unix)]
    if let Some(workspace) = listening {
        workspace.server_listens();
    }
    #[cfg(feature = "companion-direct")]
    let listener = omb_backend::write_deadline::DeadlineListener(listener);
    #[cfg(unix)]
    let router = router.into_make_service_with_connect_info::<standalone_sessions::PeerAddress>();
    let server = axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = stopping.changed().await;
        })
        .into_future();
    #[cfg(all(unix, feature = "companion-direct"))]
    let server = async {
        if let Some(lan) = lan {
            tokio::try_join!(server, lan.serve()).map(|_| ())
        } else {
            server.await
        }
    };
    tokio::pin!(server);
    let result = tokio::select! {
        result = &mut server => result,
        _ = &mut signal => {
            running.send_replace(());
            let result = match tokio::time::timeout(SHUTDOWN_DEADLINE, &mut server).await {
                Ok(result) => result,
                Err(_) => {
                    eprintln!("HTTP shutdown deadline reached");
                    Ok(())
                }
            };
            #[cfg(unix)]
            if tokio::time::timeout(SHUTDOWN_DEADLINE, workspace::drain_turns()).await.is_err() {
                eprintln!("Turn settlement deadline reached");
            }
            result
        }
    };
    drop(running);
    #[cfg(unix)]
    if let Some(refresh) = provider_refresh
        && !maintenance.is_some_and(|hold| hold.restored())
        && let Err(error) = refresh.await
    {
        eprintln!("Startup provider refresh task failed ({error})");
    }
    result
}

/// `omb-backend sqlite-version`: the linked SQLite's `sqlite_version()` and `sqlite_source_id()`, one per line.
fn print_sqlite_version() -> io::Result<()> {
    let db = rusqlite::Connection::open_in_memory().map_err(io::Error::other)?;
    let (version, source): (String, String) = db
        .query_row("SELECT sqlite_version(), sqlite_source_id()", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .map_err(io::Error::other)?;
    println!("{version}\n{source}");
    Ok(())
}

/// `omb-backend mcp agents|phone|data`: the stdio MCP server an engine starts for a turn, configured by its environment.
fn mcp_server_argument() -> Option<omb_backend::harness_mcp::StdioServer> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("mcp") {
        return None;
    }
    args.next()
        .as_deref()
        .and_then(omb_backend::harness_mcp::StdioServer::parse)
        .or_else(|| {
            eprintln!("usage: omb-backend mcp agents|phone|data");
            std::process::exit(2)
        })
}

fn serve_mcp(server: omb_backend::harness_mcp::StdioServer) -> io::Result<()> {
    omb_backend::harness_mcp::serve(
        server,
        &|name| std::env::var(name).ok(),
        io::stdin().lock(),
        io::stdout().lock(),
    )
}

/// Security invariant: the desktop's lease delegation is consumed before any other thread or
/// child process exists, so nothing this backend starts can inherit it.
#[cfg(unix)]
fn take_lease_delegation() -> Option<String> {
    const DELEGATION: &str = "OPENMAUSBOT_INTERNAL_DATA_DIR_LEASE";
    let value = std::env::var_os(DELEGATION)?;
    // SAFETY: runs first in `main` on the current-thread runtime, before any other thread starts.
    unsafe { std::env::remove_var(DELEGATION) };
    Some(value.to_string_lossy().into_owned())
}

#[cfg(unix)]
fn shutdown_signal() -> io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {},
            _ = interrupt.recv() => {},
        }
    })
}

#[cfg(not(unix))]
fn shutdown_signal() -> io::Result<impl Future<Output = ()>> {
    Ok(async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            eprintln!("cannot listen for Ctrl-C: {error}");
        }
    })
}

#[cfg(test)]
mod test_upstream;
