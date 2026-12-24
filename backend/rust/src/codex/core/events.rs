use super::*;

fn json_null_to_none(value: &Value) -> Option<&Value> {
    (!value.is_null()).then_some(value)
}

impl Core {
    pub(super) fn finish_ask(
        &mut self,
        request_id: &str,
        decision: Decision,
        message: Option<&str>,
        source: Source,
    ) -> bool {
        let Some(at) = self
            .asks
            .iter()
            .position(|ask| ask.request_id == request_id)
        else {
            return false;
        };
        let ask = self.asks.remove(at);
        match &ask.reply {
            Reply::Async => {
                self.emit(event(
                    "request.resolved",
                    json!({"requestId": request_id, "behavior": "deny", "source": source.as_str()}),
                ));
                return false;
            }
            Reply::Form(form) => {
                let content = (decision == Decision::Answer && source == Source::User)
                    .then(|| elicitation::content(form, message))
                    .flatten();
                let answered = content.is_some();
                let result = match content {
                    Some(content) => json!({"action": "accept", "content": content}),
                    None => json!({"action": "decline"}),
                };
                self.write(json!({"jsonrpc": "2.0", "id": ask.rpc_id, "result": result}));
                let behavior = if answered { "answer" } else { "deny" };
                self.emit(event(
                    "request.resolved",
                    json!({"requestId": request_id, "behavior": behavior, "source": source.as_str()}),
                ));
                return answered;
            }
            Reply::Question(questions) => {
                let result =
                    ask::question_reply(decision.as_str(), message, source.as_str(), questions);
                self.write(json!({"jsonrpc": "2.0", "id": ask.rpc_id, "result": result}));
            }
            Reply::Permission(shape) => {
                let allow = decision == Decision::Allow;
                let result = if shape.mcp {
                    if allow {
                        ask.app_allow
                            .clone()
                            .unwrap_or_else(|| json!({"action": "accept", "content": {}}))
                    } else {
                        json!({"action": "decline"})
                    }
                } else if shape.additional {
                    json!({"permissions": if allow { granted_permissions(&ask.permissions) } else { json!({}) }, "scope": "turn"})
                } else {
                    let word = match (allow, shape.legacy) {
                        (true, true) => "approved",
                        (true, false) => "accept",
                        (false, true) => "denied",
                        (false, false) => "decline",
                    };
                    json!({"decision": word})
                };
                self.write(json!({"jsonrpc": "2.0", "id": ask.rpc_id, "result": result}));
            }
        }
        self.emit(event("request.resolved", json!({"requestId": request_id, "behavior": decision.as_str(), "source": source.as_str()})));
        false
    }

    pub(super) fn server_request(&mut self, msg: &Value, now: Instant) {
        let method = msg["method"].as_str().unwrap_or_default().to_owned();
        let params = match &msg["params"] {
            Value::Null => json!({}),
            other => other.clone(),
        };
        let rpc_id = msg["id"].clone();
        let legacy = method == "execCommandApproval" || method == "applyPatchApproval";
        let is_elicitation = method == "mcpServer/elicitation/request";
        let legacy_mcp =
            is_elicitation && params["_meta"]["codex_approval_kind"] == "mcp_tool_call";
        let app = is_elicitation
            .then(|| elicitation::app_approval(&params))
            .flatten();
        let is_mcp_permission = legacy_mcp || app.is_some();
        let is_question = method == "item/tool/requestUserInput";
        let is_additional = method == "item/permissions/requestApproval";
        let is_permission = legacy
            || is_mcp_permission
            || is_additional
            || method == "item/commandExecution/requestApproval"
            || method == "item/fileChange/requestApproval";
        if !is_question && !is_permission {
            if is_elicitation {
                if self.open_form(&params, &rpc_id) {
                    return;
                }
                self.write(
                    json!({"jsonrpc": "2.0", "id": rpc_id, "result": {"action": "decline"}}),
                );
                let notice = match bounded_label(&params["serverName"]) {
                    Some(server) => json!({
                        "message": format!("{server} asked for input OpenMausBot can't show yet, so the request was declined."),
                        "text": {"key": "chat.notice.codexElicitationDeclined", "params": {"server": server}},
                    }),
                    None => json!({
                        "message": "An MCP server asked for input OpenMausBot can't show yet, so the request was declined.",
                        "text": {"key": "chat.notice.codexElicitationDeclinedGeneric"},
                    }),
                };
                self.emit(with(event("runtime.notice", json!({})), fields_of(notice)));
            } else {
                self.write(json!({"jsonrpc": "2.0", "id": rpc_id, "error": {"code": -32601, "message": format!("Unsupported server request: {method}")}}));
            }
            return;
        }
        let protocol = is_question
            .then(|| ask::parse_protocol(&params["questions"]))
            .flatten();
        if is_question && protocol.is_none() {
            let message = if params["questions"].is_array() {
                "ask needs at least one answerable question — a string id and question text each; this request sent none."
            } else {
                "ask needs params.questions to be an array of questions, each with a string id and question text."
            };
            self.write(json!({"jsonrpc": "2.0", "id": rpc_id, "error": {"code": -32602, "message": message}}));
            return;
        }
        let mcp_message = params["message"].as_str().unwrap_or_default();
        let mcp_tool = legacy_mcp
            .then(|| {
                MCP_TOOL
                    .captures(mcp_message)
                    .map(|found| found[1].to_owned())
            })
            .flatten();
        let tool = if let Some(app) = &app {
            app.tool.clone()
        } else if is_mcp_permission {
            mcp_tool.unwrap_or_else(|| "mcp".into())
        } else if is_additional {
            "permissions".into()
        } else if method == "item/fileChange/requestApproval" || method == "applyPatchApproval" {
            "edit".into()
        } else if is_question {
            "ask_user".into()
        } else {
            "shell".into()
        };
        let summary = if is_additional {
            additional_permission_summary(&params["permissions"], &params["reason"])
        } else if let Some(app) = &app {
            app.summary.clone()
        } else if is_mcp_permission {
            params["message"]
                .as_str()
                .map_or("MCP access requested".to_owned(), str::to_owned)
        } else if let Some(command) = params["command"].as_str() {
            command.to_owned()
        } else if let Some(questions) = &protocol {
            questions
                .iter()
                .map(|pair| pair.question.question.as_str())
                .collect::<Vec<_>>()
                .join(" · ")
        } else if let Some(list) = params["questions"].as_array() {
            list.iter()
                .filter_map(|q| {
                    json_null_to_none(&q["question"]).or(json_null_to_none(&q["header"]))
                })
                .filter(|text| truthy(text))
                .map(js_string)
                .collect::<Vec<_>>()
                .join(" · ")
        } else if let Some(reason) = params["reason"].as_str() {
            reason.to_owned()
        } else {
            tool.clone()
        };
        let choices = protocol.as_ref().and_then(|questions| {
            ask::choices(
                &questions
                    .iter()
                    .map(|pair| &pair.question)
                    .collect::<Vec<_>>(),
            )
        });
        let request_id = self.new_id();
        let shell = if method == "execCommandApproval"
            || method == "item/commandExecution/requestApproval"
        {
            params["command"].clone()
        } else {
            Value::Null
        };
        let cwd = match json_null_to_none(&params["cwd"]) {
            Some(cwd) => cwd.clone(),
            None if !truthy(&params["threadId"])
                || params["threadId"].as_str() == self.codex_thread_id.as_deref() =>
            {
                self.command_cwd
                    .as_ref()
                    .map_or(Value::Null, |cwd| json!(cwd))
            }
            None => Value::Null,
        };
        let mut fields = event(
            "request.opened",
            json!({"requestId": request_id, "requestType": if is_question { "question" } else { "permission" }, "tool": tool, "summary": summary}),
        );
        if let Some(code) = app.as_ref().and_then(|app| app.summary_code) {
            fields.insert("summaryCode".into(), json!(code));
        }
        if let Some(command) = permission_command(&shell, &cwd) {
            fields.insert("command".into(), command);
        }
        if let Some(line) = command_line(&shell) {
            fields.insert("commandLine".into(), json!(line));
        }
        if let Some(choices) = choices {
            fields.insert("choices".into(), json!(choices));
        }
        if let Some(questions) = &protocol {
            fields.insert(
                "questions".into(),
                Value::Array(
                    questions
                        .iter()
                        .map(|pair| pair.question.to_json())
                        .collect(),
                ),
            );
        }
        let explicit = is_additional
            || ((method == "execCommandApproval"
                || method == "item/commandExecution/requestApproval")
                && (!params["additionalPermissions"].is_null()
                    || !params["networkApprovalContext"].is_null()));
        if explicit {
            fields.insert("requiresExplicitApproval".into(), json!(true));
        }
        let reply = match protocol {
            Some(questions) => Reply::Question(questions),
            None => Reply::Permission(PermissionReply {
                legacy,
                mcp: is_mcp_permission,
                additional: is_additional,
            }),
        };
        let deadline = (!is_question).then_some(now + PERMISSION_TIMEOUT);
        self.asks.push(Ask {
            request_id,
            rpc_id,
            reply,
            permissions: params["permissions"].clone(),
            app_allow: app.map(|app| app.allow),
            deadline,
        });
        self.emit(fields);
    }

    /// `openCodexElicitationForm`: the card waits for the person with no timer; false when the schema stays declined.
    fn open_form(&mut self, params: &Value, rpc_id: &Value) -> bool {
        let form = (params["mode"] != "url")
            .then(|| elicitation::form(&params["requestedSchema"]))
            .flatten();
        let Some(form) = form else {
            return false;
        };
        let server = params["serverName"].as_str().map_or("", trim);
        let message = params["message"].as_str().map_or("", trim);
        let summary = if message.is_empty() {
            form.asks[0].question.question.clone()
        } else if server.is_empty() {
            message.to_owned()
        } else {
            format!("{server}: {message}")
        };
        let tool = if server.is_empty() {
            "mcp".to_owned()
        } else {
            format!("mcp__{server}")
        };
        let questions: Vec<Value> = form.asks.iter().map(|ask| ask.question.to_json()).collect();
        let request_id = self.new_id();
        self.asks.push(Ask {
            request_id: request_id.clone(),
            rpc_id: rpc_id.clone(),
            reply: Reply::Form(form),
            permissions: Value::Null,
            app_allow: None,
            deadline: None,
        });
        self.emit(event(
            "request.opened",
            json!({"requestId": request_id, "requestType": "question", "tool": tool, "summary": summary, "questions": questions, "declinable": true, "requiresExplicitApproval": true}),
        ));
        true
    }

    fn turn_error(&mut self, error: &Value) {
        if errors::invalid_encrypted_content(error) {
            let session = self
                .resumed_native_thread
                .then(|| self.codex_thread_id.clone())
                .flatten();
            self.note_invalid_encrypted(session);
        }
        let raw = js_string(&error["message"]);
        let refused = self
            .login
            .as_ref()
            .is_some_and(|login| (login.mark)().is_some())
            && (errors::sign_in_refused(error)
                || (self.auth_recovery && !errors::forbidden(&raw) && errors::unauthorized(&raw)));
        if self.retry_login_race(&raw, refused) {
            return;
        }
        if !refused && self.route == Route::Own && errors::missing_credentials(&raw) {
            self.forget_login = true;
        }
        let message = if refused {
            errors::sign_in_expired(&raw)
        } else {
            errors::user_error(
                &raw,
                self.route,
                Some(&error["codexErrorInfo"]),
                self.notice_plan,
            )
        };
        let setup = refused || errors::classify(&raw, None).reason == "auth";
        if message == self.last_error && (self.last_error_setup || !setup) {
            return;
        }
        self.last_error = message.clone();
        self.last_error_setup |= setup;
        let mut fields = event("runtime.error", json!({"message": message}));
        if setup {
            fields.insert("setup".into(), json!(true));
        }
        errors::limit_facts(
            &raw,
            self.route,
            Some(&error["codexErrorInfo"]),
            &mut fields,
            jiff::Timestamp::now().as_millisecond(),
        );
        self.emit(fields);
    }

    /// Each bot's Codex reads auth.json when it starts, possibly while another one rewrites it: relaunch once.
    fn retry_login_race(&mut self, raw: &str, refused: bool) -> bool {
        let missing = errors::missing_credentials(raw);
        let streamed = self.streamed;
        let Some(login) = self.login.as_mut() else {
            return false;
        };
        if login.race_retried
            || streamed
            || login.attempt >= login.max_attempts - 1
            || !(refused || missing)
        {
            return false;
        }
        let Some(mark) = (login.mark)() else {
            return false;
        };
        if !missing && login.launched.as_deref() == Some(&mark) {
            return false;
        }
        login.race_retried = true;
        self.abandoned = true;
        self.relaunch_request = Some(Relaunch {
            reason: "auth".into(),
            message: raw.to_owned(),
            failed_stop: "auth_required",
        });
        true
    }

    pub(super) fn notification(&mut self, msg: &Value) {
        let method = msg["method"].as_str().unwrap_or_default();
        let params = &msg["params"];
        if method == "mcpServer/startupStatus/updated" {
            self.startup.record(params);
            if !self.startup.team_noticed
                && params["name"] == "agents"
                && params["status"] == "failed"
            {
                self.startup.team_noticed = true;
                self.emit(event(
                    "runtime.notice",
                    json!({"message": "This bot's team tools didn't connect, so it couldn't reach other bots this time. They reconnect on your next message."}),
                ));
            }
            return;
        }
        let connection_error =
            method == "error" && params.get("threadId").is_none() && params.get("turnId").is_none();
        if !connection_error {
            if self.codex_thread_id.is_none()
                || params["threadId"].as_str() != self.codex_thread_id.as_deref()
            {
                return;
            }
            if self.codex_turn_id.is_none()
                && method == "thread/tokenUsage/updated"
                && truthy(&params["tokenUsage"]["total"])
            {
                let total = &params["tokenUsage"]["total"];
                self.usage_baseline = Some(Usage {
                    input: number_or_zero(&total["inputTokens"]),
                    output: number_or_zero(&total["outputTokens"]),
                    cached_input: Some(number_or_zero(&total["cachedInputTokens"])),
                });
                return;
            }
            let Some(codex_turn) = self.codex_turn_id.clone() else {
                if self.starting_native_turn {
                    if self.early.len() >= MAX_EARLY_NOTIFICATIONS {
                        self.settle(false, Some("too_many_events_before_turn_start".into()));
                    } else {
                        self.early.push(msg.clone());
                    }
                }
                return;
            };
            let event_turn = if method == "turn/started" || method == "turn/completed" {
                &params["turn"]["id"]
            } else {
                &params["turnId"]
            };
            let guardian_thread_scoped = method == "guardianWarning" && event_turn.is_null();
            if event_turn.as_str() != Some(codex_turn.as_str()) && !guardian_thread_scoped {
                return;
            }
        }
        if method.starts_with("item/") && params["item"]["type"] != "userMessage" {
            self.streamed = true;
        }
        match method {
            "guardianWarning" => {
                if params["message"]
                    .as_str()
                    .is_some_and(|text| REVIEW_TIMEOUT.is_match(text))
                {
                    self.review_warning = true;
                }
            }
            "item/autoApprovalReview/completed" => self.review_completed(params),
            "item/agentMessage/delta" => {
                if let Some(delta) = params["delta"].as_str().filter(|delta| !delta.is_empty()) {
                    self.saw_stream_delta = true;
                    let item = message_item(&json!({"id": params["itemId"]}));
                    self.emit(with(
                        item,
                        event(
                            "content.delta",
                            json!({"streamKind": "assistant_text", "delta": delta}),
                        ),
                    ));
                }
            }
            "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
                if let Some(delta) = params["delta"].as_str().filter(|delta| !delta.is_empty()) {
                    self.emit(event(
                        "content.delta",
                        json!({"streamKind": "reasoning_text", "delta": delta}),
                    ));
                }
            }
            "item/commandExecution/outputDelta" => {
                if let (Some(item_id), Some(delta)) = (
                    non_empty_str(&params["itemId"]),
                    non_empty_str(&params["delta"]),
                ) {
                    self.emit(event(
                        "item.output",
                        json!({"itemType": "tool", "itemId": item_id, "text": delta}),
                    ));
                }
            }
            "item/started" => self.item_started(params),
            "item/completed" => self.item_completed(params),
            "thread/tokenUsage/updated" => self.token_usage(params),
            "turn/plan/updated" => {
                let plan = plan_checklist(&params["plan"])
                    .filter(|plan| self.last_plan.as_deref() != Some(plan));
                if let Some(plan) = plan {
                    self.last_plan = Some(plan.clone());
                    let item_id = format!("plan-{}", self.new_id());
                    let input = tool_detail_preview(Some(&json!(plan)));
                    let mut started =
                        json!({"itemType": "tool", "itemId": item_id, "title": "update_plan"});
                    if let Some(input) = input {
                        started["input"] = json!(input);
                    }
                    self.emit(with(event("item.started", json!({})), fields_of(started)));
                    self.emit(event(
                        "item.completed",
                        json!({"itemType": "tool", "itemId": item_id, "ok": true}),
                    ));
                }
            }
            "turn/completed" => self.turn_completed(params),
            "item/fileChange/patchUpdated" => {
                if let Some(Value::Object(progress)) = super::super::progress::patch(params) {
                    self.emit(progress);
                }
            }
            "modelProvider/authRecoveryStarted" => self.auth_recovery = true,
            "modelProvider/authRecoveryCompleted" => self.auth_recovery = false,
            "error" => {
                let error = if params["error"].is_object() {
                    params["error"].clone()
                } else {
                    json!({"message": params["message"]})
                };
                if !truthy(&error["message"]) {
                    return;
                }
                if params["willRetry"] == true {
                    if errors::invalid_encrypted_content(&error) {
                        let session = self
                            .resumed_native_thread
                            .then(|| self.codex_thread_id.clone())
                            .flatten();
                        self.note_invalid_encrypted(session);
                    }
                    self.retry_error = js_string(&error["message"]);
                    return;
                }
                self.turn_error(&error);
            }
            _ => {}
        }
    }

    fn item_started(&mut self, params: &Value) {
        let item = if params["item"].is_null() {
            json!({})
        } else {
            params["item"].clone()
        };
        let kind = item["type"].as_str().unwrap_or_default();
        let title = match kind {
            "commandExecution" => Some(if item["command"].is_null() {
                json!("shell")
            } else {
                json!(js_string(&item["command"]))
            }),
            "fileChange" => Some(json!("edit")),
            "mcpToolCall" => Some(
                [&item["tool"], &item["name"]]
                    .into_iter()
                    .find(|v| !v.is_null())
                    .cloned()
                    .unwrap_or_else(|| json!("mcp")),
            ),
            "webSearch" => Some(json!("web_search")),
            _ => None,
        };
        let Some(title) = title else { return };
        let mut fields = event("item.started", json!({"itemType": "tool", "title": title}));
        if !item["id"].is_null() {
            fields.insert("itemId".into(), item["id"].clone());
        }
        let input = match kind {
            "commandExecution" => {
                let mut shown = Fields::new();
                for key in ["command", "cwd"] {
                    if let Some(value) = item.get(key) {
                        shown.insert(key.into(), value.clone());
                    }
                }
                tool_detail_preview(Some(&Value::Object(shown)))
            }
            "mcpToolCall" => tool_detail_preview(item.get("arguments")),
            "fileChange" => tool_detail_preview(item.get("changes")),
            _ => tool_detail_preview(item.get("query")),
        };
        if kind == "commandExecution"
            && let Some(command) = item["command"].as_str()
        {
            fields.insert("summary".into(), json!(command_summary(command)));
        }
        if let Some(input) = input {
            fields.insert("input".into(), json!(input));
        }
        self.emit(fields);
    }

    fn item_completed(&mut self, params: &Value) {
        let item = if params["item"].is_null() {
            json!({})
        } else {
            params["item"].clone()
        };
        let kind = item["type"].as_str().unwrap_or_default();
        let status = item["status"].as_str();
        match kind {
            "agentMessage" => {
                if let Some(text) = item["text"].as_str().filter(|text| !is_blank(text)) {
                    self.last_text = text.to_owned();
                    if !self.saw_stream_delta {
                        self.emit(with(
                            message_item(&item),
                            event(
                                "content.delta",
                                json!({"streamKind": "assistant_text", "delta": text}),
                            ),
                        ));
                    }
                    self.saw_stream_delta = false;
                    self.emit(with(
                        message_item(&item),
                        event(
                            "item.completed",
                            json!({"itemType": "assistant_text", "text": text}),
                        ),
                    ));
                }
                self.open_async_question(&item);
            }
            "imageGeneration" if status != Some("failed") => {
                if let Some(data) = item["result"].as_str().filter(|data| !is_blank(data)) {
                    let mut fields = event(
                        "item.completed",
                        json!({"itemType": "assistant_image", "data": data}),
                    );
                    if !item["id"].is_null() {
                        fields.insert("itemId".into(), item["id"].clone());
                    }
                    if let Some(alt) = item["revisedPrompt"].as_str() {
                        fields.insert("alt".into(), json!(alt));
                    }
                    self.emit(fields);
                }
            }
            "commandExecution" | "fileChange" | "mcpToolCall" | "webSearch" => {
                let shown = match kind {
                    "commandExecution" => {
                        let mut shown = Fields::new();
                        for (key, from) in
                            [("output", "aggregatedOutput"), ("exitCode", "exitCode")]
                        {
                            if let Some(value) = item.get(from) {
                                shown.insert(key.into(), value.clone());
                            }
                        }
                        tool_detail_preview(Some(&Value::Object(shown)))
                    }
                    "mcpToolCall" => tool_detail_preview(
                        item.get("error")
                            .filter(|v| !v.is_null())
                            .or_else(|| item.get("result")),
                    ),
                    "fileChange" => tool_detail_preview(item.get("changes")),
                    _ => tool_detail_preview(item.get("action")),
                };
                let mut fields = event(
                    "item.completed",
                    json!({"itemType": "tool", "ok": status != Some("failed") && status != Some("declined")}),
                );
                if !item["id"].is_null() {
                    fields.insert("itemId".into(), item["id"].clone());
                }
                if let Some(shown) = shown {
                    fields.insert("output".into(), json!(shown));
                }
                self.emit(fields);
            }
            "reasoning" => self.emit(event(
                "item.updated",
                json!({"itemType": "reasoning", "tokens": null}),
            )),
            "contextCompaction" => {
                self.compacted = true;
                self.emit(event("context.compacted", json!({})));
            }
            _ => {}
        }
    }

    fn open_async_question(&mut self, item: &Value) {
        if item["delivery"] != "async" {
            return;
        }
        let Some(questions) = ask::parse_async(&item["questions"]) else {
            return;
        };
        let request_id = self.new_id();
        let refs: Vec<&ask::Question> = questions.iter().collect();
        let mut fields = event(
            "request.opened",
            json!({
                "requestId": request_id, "requestType": "question", "tool": "ask_user",
                "summary": ask::summary(&refs),
                "questions": questions.iter().map(ask::Question::to_json).collect::<Vec<_>>(),
            }),
        );
        if let Some(choices) = ask::choices(&refs) {
            fields.insert("choices".into(), json!(choices));
        }
        self.asks.push(Ask {
            request_id,
            rpc_id: Value::Null,
            reply: Reply::Async,
            app_allow: None,
            permissions: Value::Null,
            deadline: None,
        });
        self.emit(fields);
    }

    fn token_usage(&mut self, params: &Value) {
        let usage = &params["tokenUsage"];
        let (total, last) = (&usage["total"], &usage["last"]);
        if truthy(total) {
            let base = self.usage_baseline.clone().unwrap_or(Usage {
                input: 0.0,
                output: 0.0,
                cached_input: Some(0.0),
            });
            let now = (
                number_or_zero(&total["inputTokens"]),
                number_or_zero(&total["outputTokens"]),
                number_or_zero(&total["cachedInputTokens"]),
            );
            self.usage = Some(Usage {
                input: (now.0 - base.input).max(0.0),
                output: (now.1 - base.output).max(0.0),
                cached_input: total["cachedInputTokens"]
                    .is_number()
                    .then(|| (now.2 - base.cached_input.unwrap_or(0.0)).max(0.0)),
            });
        } else if truthy(last) {
            self.usage = Some(Usage {
                input: number_or_zero(&last["inputTokens"]),
                output: number_or_zero(&last["outputTokens"]),
                cached_input: last["cachedInputTokens"]
                    .is_number()
                    .then(|| number_or_zero(&last["cachedInputTokens"])),
            });
        }
        if !truthy(total) {
            return;
        }
        let or_zero = |value: &Value| {
            if value.is_null() {
                json!(0)
            } else {
                value.clone()
            }
        };
        let mut fields = event(
            "thread.token-usage.updated",
            json!({"input": or_zero(&total["inputTokens"]), "output": or_zero(&total["outputTokens"])}),
        );
        if total["reasoningOutputTokens"].is_number() {
            fields.insert("reasoning".into(), total["reasoningOutputTokens"].clone());
        }
        if total["cachedInputTokens"].is_number() {
            fields.insert("cachedInput".into(), total["cachedInputTokens"].clone());
        }
        let context = count(&last["totalTokens"]).or_else(|| {
            count(&last["inputTokens"])
                .zip(count(&last["outputTokens"]))
                .map(|(a, b)| a + b)
        });
        if let Some(context) = context {
            fields.insert("contextTokens".into(), json!(context));
        }
        if let Some(window) = usage["modelContextWindow"].as_f64().filter(|w| *w > 0.0) {
            fields.insert("contextWindow".into(), number(window));
        }
        self.emit(fields);
    }

    fn turn_completed(&mut self, params: &Value) {
        if self.review_warning && !self.timed_out_review {
            self.review_notice("warning", None);
        }
        let turn = if params["turn"].is_null() {
            json!({})
        } else {
            params["turn"].clone()
        };
        let status = turn["status"].as_str();
        if status != Some("completed") {
            if turn["error"]["message"].is_string() {
                self.turn_error(&turn["error"]);
            } else if status == Some("failed")
                && self.last_error.is_empty()
                && !self.retry_error.is_empty()
            {
                let retry = json!({"message": self.retry_error});
                self.turn_error(&retry);
            }
        }
        if self.abandoned {
            return;
        }
        if let Some(Value::Object(notice)) = super::super::rollout::notice(self.rollout.as_ref()) {
            self.emit(with(event("runtime.notice", json!({})), notice));
        }
        let ok = status == Some("completed");
        let reason = if ok {
            None
        } else if errors::classify(&self.last_error, None).reason == "provider_safety" {
            Some("provider_safety".to_owned())
        } else if !self.stop_requested && self.invalid_encrypted {
            Some("invalid_encrypted_content".to_owned())
        } else if !self.last_error.is_empty() {
            Some(self.last_error.clone())
        } else if truthy(&turn["status"]) {
            Some(js_string(&turn["status"]))
        } else {
            Some("failed".to_owned())
        };
        self.settle(ok, reason);
    }

    fn review_completed(&mut self, params: &Value) {
        let status = params["review"]["status"].as_str().unwrap_or_default();
        if status != "timedOut" && status != "denied" {
            return;
        }
        let Some(review_id) = non_empty_str(&params["reviewId"]) else {
            return;
        };
        if !self.seen_reviews.insert(review_id.to_owned()) {
            return;
        }
        if status == "timedOut" {
            self.timed_out_review = true;
        }
        self.review_notice(status, Some(&params["action"]));
    }

    fn review_notice(&mut self, status: &str, action: Option<&Value>) {
        let mode = self.retry_mode.clone();
        if status == "warning" {
            self.emit(event("runtime.error", json!({"message": format!("Codex automatic review reported a timeout. Check what ran before retrying. Retry stays {mode}. Select Ask for human approval in approval settings.")})));
            return;
        }
        let command = action
            .filter(|action| action["type"] == "command")
            .map(|action| command_summary(action["command"].as_str().unwrap_or_default()));
        let target = match command.filter(|text| !text.is_empty()) {
            Some(text) => format!(": \"{}\"", super::super::text::slice_utf16(&text, 30)),
            None => " for the requested action".to_owned(),
        };
        let outcome = if status == "timedOut" {
            "timed out"
        } else {
            "denied"
        };
        self.emit(event("runtime.error", json!({"message": format!("Codex automatic review {outcome}{target}. Action did not run. Retry stays {mode}. Select Ask for human approval in approval settings.")})));
    }
}
