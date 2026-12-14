--------------------------- MODULE WorkspaceLease ---------------------------
(***************************************************************************)
(* Workspace lease election and desktop delegation, as implemented by      *)
(*   Rust: backend/rust/src/workspace_lease.rs (worktree .worktrees/reads)  *)
(*   Node: electron/data-dir-lease.mjs @ 0674580efe91 (pinned reference)    *)
(*                                                                         *)
(* One step = one file-system syscall or one liveness probe.  Shared       *)
(* state is only what lives on disk (root lease, child-slot lease, reaper  *)
(* election chains) plus the kernel process table (alive/inc).             *)
(*                                                                         *)
(* Processes:                                                              *)
(*   "N"  Node root acquirer      (acquireDataDirLease)                    *)
(*   "R"  Rust root acquirer      (WorkspaceLease::acquire)                *)
(*   "P"  Electron desktop parent (Node acquireDataDirLease + capability)  *)
(*   "C"  delegated child, Rust (acquire_delegated) or Node                *)
(*        (validateChildDelegation), per ChildImpl                         *)
(*   "X"  Rust rescuer, only used by the liveness check (phase "rescue")   *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    RootProcs,    \* subset of {"N","R"}
    ChildImpl,    \* "rust" | "node"
    Detect,       \* TRUE: Linux start-ticks detect PID reuse; FALSE: macOS
    MaxTok,       \* lease tokens (UUIDv4) available in the run phase
    MaxGen,       \* MAX_REAPER_GENERATIONS (128 in both implementations)
    MaxCrashes,   \* SIGKILLs in the run phase
    MaxRestarts,  \* new incarnations reusing a dead PID
    MaxSpawns,    \* child launches by P
    ForeignCap,   \* allow P to hand C a capability naming another live owner
    CrossIncCap,  \* allow a PID-reusing P to hand out a dead predecessor's token
    CheckRescue   \* enable the rescue phase used for liveness

Procs   == RootProcs \cup {"P", "C", "X"}
Forged  == 999                       \* a well-formed UUID never issued
TokBound == MaxTok + 2
NoRec   == [pid |-> "none", inc |-> 0, tok |-> 0]

Impl(p) == IF p = "N" \/ p = "P" THEN "node"
           ELSE IF p = "C" THEN ChildImpl ELSE "rust"
IsChild(p) == p = "C"

VARIABLES
    alive, inc,        \* process table: PID slot p is running incarnation inc[p]
    st,                \* per-process program counter and locals
    rootL, childL,     \* <dir>/openmausbot-server.lease, <dir>/.openmausbot-server-child/openmausbot-server.lease
    chain,             \* chain[t] = election records lease.reap-t, lease.reap-t-<digest>, ... (never unlinked)
    nextTok,
    cap, spawnInc,     \* capability handed to C, and the incarnation of P that spawned C
    everRoot,          \* history: every record ever linked as root lease
    crashes, restarts, spawns, phase,
    stolen,            \* history: a record of a live incarnation was unlinked by someone else
    wrongUnlink,       \* history: an unlink removed a record other than the one the remover checked
    entryLive,         \* history: C's last admitting check saw a live record matching cap
    entryParent        \* history: C's capability names the process that actually spawned it

vars == <<alive, inc, st, rootL, childL, chain, nextTok, cap, spawnInc, everRoot,
          crashes, restarts, spawns, phase, stolen, wrongUnlink, entryLive, entryParent>>

-----------------------------------------------------------------------------
(* Liveness probes.  prove_dead (Rust) / !ownerIsAlive (Node), same machine *)
(* and boot.  kill(pid,0) sees any process in the PID slot; start ticks     *)
(* (Linux) tell incarnations apart, macOS cannot.                           *)
Dead(r) == ~alive[r.pid] \/ (Detect /\ inc[r.pid] # r.inc)
Live(r) == alive[r.pid] /\ inc[r.pid] = r.inc

\* getppid() == capability pid; after the spawner exits the child is reparented.
PpidOk == cap.pid = "P" /\ alive["P"] /\ inc["P"] = spawnInc

Lease(p) == IF IsChild(p) THEN childL ELSE rootL
MyRec(p) == [pid |-> p, inc |-> inc[p], tok |-> st[p].tok]
Owner(p) == alive[p] /\ st[p].pc = "owner"

SetLease(p, v) ==
    IF IsChild(p) THEN childL' = v /\ UNCHANGED rootL
                  ELSE rootL' = v /\ UNCHANGED childL

Goto(p, l) == st' = [st EXCEPT ![p].pc = l]
Call(p, r) == st' = [st EXCEPT ![p].pc = "ck_read", ![p].ret = r]

\* Where each implementation goes next.
ToLink(p)    == IF Impl(p) = "rust" THEN Call(p, "link") ELSE Goto(p, "link")
AfterWin(p)  == IF Impl(p) = "rust" THEN Call(p, "rp_cmp") ELSE Goto(p, "rp_cmp")
AfterLink(p) == IF Impl(p) = "rust" \/ IsChild(p) THEN Call(p, "owner")
                ELSE Goto(p, "owner")             \* Node root: no post-link check

Ghost == <<nextTok, cap, spawnInc, everRoot, crashes, restarts, spawns, phase,
           stolen, wrongUnlink, entryLive, entryParent>>
FS == <<rootL, childL, chain>>

\* Attempt ends without a lease.  A child server that cannot lease exits.
Finish(p) ==
    IF IsChild(p) THEN /\ alive' = [alive EXCEPT ![p] = FALSE]
                       /\ st' = [st EXCEPT ![p].pc = "dead"]
                  ELSE /\ Goto(p, "idle") /\ UNCHANGED alive

\* Error.  After a successful link the lease is dropped (Rust Drop / Node release()).
Fail(p) ==
    IF st[p].ret = "owner" THEN Goto(p, "rel_read") /\ UNCHANGED alive
                           ELSE Finish(p)

-----------------------------------------------------------------------------
Init ==
    /\ alive = [p \in Procs |-> p # "C"]
    /\ inc = [p \in Procs |-> IF p = "C" THEN 0 ELSE 1]
    /\ st = [p \in Procs |-> [pc |-> IF p = "C" THEN "dead" ELSE IF p = "X" THEN "off" ELSE "idle",
                              tok |-> 0, snap |-> NoRec, csnap |-> NoRec,
                              tgt |-> 0, gen |-> 0, ret |-> "link"]]
    /\ rootL = NoRec /\ childL = NoRec
    /\ chain = [t \in 1..TokBound |-> << >>]
    /\ nextTok = 1
    /\ cap = [pid |-> "P", tok |-> Forged] /\ spawnInc = 0
    /\ everRoot = {}
    /\ crashes = 0 /\ restarts = 0 /\ spawns = 0 /\ phase = "run"
    /\ stolen = FALSE /\ wrongUnlink = FALSE
    /\ entryLive = TRUE /\ entryParent = TRUE

\* Root acquire begins: Record::current() takes a fresh UUID; the candidate file
\* (O_EXCL, name has pid+token) is private and never contended, so it is not modelled.
\* First step is the delegated-child guard (Rust check_delegated, Node assertNoLiveDelegatedChild).
Start(p) ==
    /\ alive[p] /\ ~IsChild(p) /\ st[p].pc = "idle"
    /\ IF p = "X" THEN phase = "rescue" /\ nextTok <= TokBound
                  ELSE phase = "run" /\ nextTok <= MaxTok
    /\ st' = [st EXCEPT ![p].pc = "ck_read", ![p].ret = "link", ![p].tok = nextTok]
    /\ nextTok' = nextTok + 1
    /\ UNCHANGED <<alive, inc, FS, cap, spawnInc, everRoot, crashes, restarts, spawns,
                   phase, stolen, wrongUnlink, entryLive, entryParent>>

\* ---- check(): read step ------------------------------------------------
\* root:        read <dir>/.openmausbot-server-child/lease
\* Rust child:  validate_parent: getppid()==pid, then read root lease
\* Node child:  matchesLiveParent: read root lease
CkRead(p) ==
    /\ alive[p] /\ st[p].pc = "ck_read"
    /\ IF ~IsChild(p) THEN
          IF childL = NoRec
          THEN /\ Goto(p, st[p].ret) /\ UNCHANGED <<alive, entryLive>>
          ELSE /\ st' = [st EXCEPT ![p].csnap = childL, ![p].pc = "ck_probe"]
               /\ UNCHANGED <<alive, entryLive>>
       ELSE IF Impl(p) = "rust" /\ ~PpidOk
          THEN Fail(p) /\ UNCHANGED entryLive
          ELSE /\ st' = [st EXCEPT ![p].csnap = rootL, ![p].pc = "ck_probe"]
               /\ UNCHANGED <<alive, entryLive>>
    /\ UNCHANGED <<inc, FS, nextTok, cap, spawnInc, everRoot, crashes, restarts, spawns,
                   phase, stolen, wrongUnlink, entryParent>>

ParentMatches(p) ==
    LET r == st[p].csnap IN
    /\ r # NoRec /\ r.pid = cap.pid /\ r.tok = cap.tok
    /\ IF Impl(p) = "rust"
       THEN (Detect => Live(r)) /\ PpidOk      \* start ticks (Linux) and second getppid()
       ELSE ~Dead(r)                           \* ownerIsAlive(owner, ppid)

\* ---- check(): probe step ------------------------------------------------
CkProbe(p) ==
    /\ alive[p] /\ st[p].pc = "ck_probe"
    /\ LET ok == IF IsChild(p) THEN ParentMatches(p) ELSE Dead(st[p].csnap) IN
       IF ok
       THEN /\ Goto(p, st[p].ret) /\ UNCHANGED alive
            /\ entryLive' = IF IsChild(p) /\ st[p].ret = "owner"
                            THEN Live(st[p].csnap) ELSE entryLive
       ELSE Fail(p) /\ UNCHANGED entryLive
    /\ UNCHANGED <<inc, FS, nextTok, cap, spawnInc, everRoot, crashes, restarts, spawns,
                   phase, stolen, wrongUnlink, entryParent>>

\* ---- link(candidate, lease): atomic exclusive create (EEXIST if present) --
Link(p) ==
    /\ alive[p] /\ st[p].pc = "link"
    /\ IF Lease(p) = NoRec
       THEN /\ SetLease(p, MyRec(p))
            /\ everRoot' = IF IsChild(p) THEN everRoot ELSE everRoot \cup {MyRec(p)}
            /\ AfterLink(p)
       ELSE /\ Goto(p, "rt_read") /\ UNCHANGED <<rootL, childL, everRoot>>
    /\ UNCHANGED <<alive, inc, chain, nextTok, cap, spawnInc, crashes, restarts, spawns,
                   phase, stolen, wrongUnlink, entryLive, entryParent>>

\* retire_dead_owner / Node loop: read the lease record
RtRead(p) ==
    /\ alive[p] /\ st[p].pc = "rt_read"
    /\ IF Lease(p) = NoRec
       THEN ToLink(p)
       ELSE st' = [st EXCEPT ![p].snap = Lease(p), ![p].pc = "rt_probe"]
    /\ UNCHANGED <<alive, inc, FS, Ghost>>

RtProbe(p) ==
    /\ alive[p] /\ st[p].pc = "rt_probe"
    /\ IF Dead(st[p].snap)
       THEN /\ st' = [st EXCEPT ![p].tgt = st[p].snap.tok, ![p].gen = 0, ![p].pc = "rp_link"]
            /\ UNCHANGED alive
       ELSE Fail(p)
    /\ UNCHANGED <<inc, FS, Ghost>>

\* claim_reaper / claimReaperAuthority: link to lease.reap-<target>[-<digest>]
RpLink(p) ==
    /\ alive[p] /\ st[p].pc = "rp_link"
    /\ LET t == st[p].tgt IN
       IF Len(chain[t]) = st[p].gen
       THEN /\ chain' = [chain EXCEPT ![t] = Append(@, [pid |-> p, inc |-> inc[p]])]
            /\ AfterWin(p)
       ELSE /\ Goto(p, "rp_probe") /\ UNCHANGED chain
    /\ UNCHANGED <<alive, inc, rootL, childL, Ghost>>

\* The election record is immutable, so reading it and probing its pid is one step.
RpProbe(p) ==
    /\ alive[p] /\ st[p].pc = "rp_probe"
    /\ LET t == st[p].tgt  g == st[p].gen IN
       IF Dead(chain[t][g + 1])
       THEN IF g + 1 >= MaxGen
            THEN Fail(p)
            ELSE /\ st' = [st EXCEPT ![p].gen = g + 1, ![p].pc = "rp_link"]
                 /\ UNCHANGED alive
       ELSE Fail(p)
    /\ UNCHANGED <<inc, FS, Ghost>>

\* Rust: bytes == snapshot; Node: token == expected.token (tokens are unique).
RpCmp(p) ==
    /\ alive[p] /\ st[p].pc = "rp_cmp"
    /\ IF Lease(p) = st[p].snap THEN Goto(p, "rp_probe2") ELSE ToLink(p)
    /\ UNCHANGED <<alive, inc, FS, Ghost>>

RpProbe2(p) ==
    /\ alive[p] /\ st[p].pc = "rp_probe2"
    /\ IF Dead(st[p].snap) THEN Goto(p, "rp_unlink") /\ UNCHANGED alive ELSE Fail(p)
    /\ UNCHANGED <<inc, FS, Ghost>>

\* unlink(lease): removes whatever is at the name now (ENOENT tolerated).
RpUnlink(p) ==
    /\ alive[p] /\ st[p].pc = "rp_unlink"
    /\ LET cur == Lease(p) IN
       /\ stolen' = (stolen \/ (cur # NoRec /\ Live(cur)))
       /\ wrongUnlink' = (wrongUnlink \/ (cur # NoRec /\ cur # st[p].snap))
    /\ SetLease(p, NoRec)
    /\ ToLink(p)
    /\ UNCHANGED <<alive, inc, chain, nextTok, cap, spawnInc, everRoot, crashes, restarts,
                   spawns, phase, entryLive, entryParent>>

\* ---- release ---------------------------------------------------------------
\* Node root release() first runs assertNoLiveDelegatedChild; Rust Drop and the Node
\* child lease (guardDelegatedChild:false) go straight to the compare-and-unlink.
Release(p) ==
    /\ alive[p] /\ st[p].pc = "owner" /\ p # "X"
    /\ IF Impl(p) = "node" /\ ~IsChild(p) THEN Goto(p, "nrel_read") ELSE Goto(p, "rel_read")
    /\ UNCHANGED <<alive, inc, FS, Ghost>>

NRelRead(p) ==
    /\ alive[p] /\ st[p].pc = "nrel_read"
    /\ IF childL = NoRec THEN Goto(p, "rel_read")
       ELSE st' = [st EXCEPT ![p].csnap = childL, ![p].pc = "nrel_probe"]
    /\ UNCHANGED <<alive, inc, FS, Ghost>>

NRelProbe(p) ==   \* live child: release() throws, the parent still holds the lease
    /\ alive[p] /\ st[p].pc = "nrel_probe"
    /\ Goto(p, IF Dead(st[p].csnap) THEN "rel_read" ELSE "owner")
    /\ UNCHANGED <<alive, inc, FS, Ghost>>

RelRead(p) ==
    /\ alive[p] /\ st[p].pc = "rel_read"
    /\ IF Lease(p) = MyRec(p) THEN Goto(p, "rel_unlink") /\ UNCHANGED alive
       ELSE Finish(p)
    /\ UNCHANGED <<inc, FS, Ghost>>

RelUnlink(p) ==
    /\ alive[p] /\ st[p].pc = "rel_unlink"
    /\ wrongUnlink' = (wrongUnlink \/ (Lease(p) # NoRec /\ Lease(p) # MyRec(p)))
    /\ SetLease(p, NoRec)
    /\ Finish(p)
    /\ UNCHANGED <<inc, chain, nextTok, cap, spawnInc, everRoot, crashes, restarts, spawns,
                   phase, stolen, entryLive, entryParent>>

-----------------------------------------------------------------------------
(* Environment *)

CapChoices ==
    {[pid |-> "P", tok |-> r.tok] :
        r \in {r \in everRoot : r.pid = "P" /\ (CrossIncCap \/ r.inc = inc["P"])}}
    \cup {[pid |-> "P", tok |-> Forged]}
    \cup (IF ForeignCap /\ rootL # NoRec /\ rootL.pid # "P"
          THEN {[pid |-> rootL.pid, tok |-> rootL.tok]} ELSE {})

\* P launches the utility server with OPENMAUSBOT_INTERNAL_DATA_DIR_LEASE=v1:<pid>:<token>.
\* The token may be its current lease's, a stale one from an earlier lease, or forged.
Spawn ==
    /\ phase = "run" /\ alive["P"] /\ ~alive["C"]
    /\ spawns < MaxSpawns /\ nextTok <= MaxTok
    /\ \E c \in CapChoices :
          /\ cap' = c
          /\ entryParent' = (c.pid = "P")
    /\ spawnInc' = inc["P"]
    /\ alive' = [alive EXCEPT !["C"] = TRUE]
    /\ inc' = [inc EXCEPT !["C"] = @ + 1]
    /\ st' = [st EXCEPT !["C"] = [pc |-> "ck_read", tok |-> nextTok, snap |-> NoRec,
                                  csnap |-> NoRec, tgt |-> 0, gen |-> 0, ret |-> "link"]]
    /\ nextTok' = nextTok + 1
    /\ spawns' = spawns + 1
    /\ entryLive' = TRUE
    /\ UNCHANGED <<FS, everRoot, crashes, restarts, phase, stolen, wrongUnlink>>

\* SIGKILL at any point; the process's files stay behind.
Crash(p) ==
    /\ phase = "run" /\ p # "X" /\ alive[p] /\ crashes < MaxCrashes
    /\ alive' = [alive EXCEPT ![p] = FALSE]
    /\ st' = [st EXCEPT ![p].pc = "dead"]
    /\ crashes' = crashes + 1
    /\ UNCHANGED <<inc, FS, nextTok, cap, spawnInc, everRoot, restarts, spawns, phase,
                   stolen, wrongUnlink, entryLive, entryParent>>

\* A new process gets the dead process's PID.
Restart(p) ==
    /\ phase = "run" /\ p \in RootProcs \cup {"P"} /\ ~alive[p] /\ restarts < MaxRestarts
    /\ alive' = [alive EXCEPT ![p] = TRUE]
    /\ inc' = [inc EXCEPT ![p] = @ + 1]
    /\ st' = [st EXCEPT ![p].pc = "idle"]
    /\ restarts' = restarts + 1
    /\ UNCHANGED <<FS, nextTok, cap, spawnInc, everRoot, crashes, spawns, phase,
                   stolen, wrongUnlink, entryLive, entryParent>>

\* Liveness harness: every OpenMausBot process is killed at once, then a Rust
\* acquirer runs alone.
EnterRescue ==
    /\ CheckRescue /\ phase = "run"
    /\ alive' = [p \in Procs |-> p = "X"]
    /\ st' = [p \in Procs |-> IF p = "X" THEN [st[p] EXCEPT !.pc = "idle"]
                              ELSE [st[p] EXCEPT !.pc = "dead"]]
    /\ phase' = "rescue"
    /\ UNCHANGED <<inc, FS, nextTok, cap, spawnInc, everRoot, crashes, restarts, spawns,
                   stolen, wrongUnlink, entryLive, entryParent>>

Step(p) ==
    \/ Start(p) \/ CkRead(p) \/ CkProbe(p) \/ Link(p) \/ RtRead(p) \/ RtProbe(p)
    \/ RpLink(p) \/ RpProbe(p) \/ RpCmp(p) \/ RpProbe2(p) \/ RpUnlink(p)
    \/ Release(p) \/ NRelRead(p) \/ NRelProbe(p) \/ RelRead(p) \/ RelUnlink(p)

Next ==
    \/ \E p \in Procs : Step(p) \/ Crash(p) \/ Restart(p)
    \/ Spawn
    \/ EnterRescue

Spec == Init /\ [][Next]_vars

\* X must keep trying: fair on its own steps.
LiveSpec == Spec /\ WF_vars(Step("X"))

-----------------------------------------------------------------------------
(* Properties *)

\* q holds the root lease whose token it handed to the child.
Delegates(q, c) == c = "C" /\ cap.pid = q /\ st[q].tok = cap.tok

MutualExclusion ==
    \A p, q \in Procs :
        (p # q /\ Owner(p) /\ Owner(q)) => (Delegates(p, q) \/ Delegates(q, p))

\* Weaker form: two root owners never coexist.
RootExclusion ==
    \A p, q \in Procs \ {"C"} : (p # q /\ Owner(p) /\ Owner(q)) => FALSE

\* Recovery never removes a record whose process is still running.
NoTheft == ~stolen
NoBlindUnlink == ~wrongUnlink

\* A child owns only if its admitting check saw the delegating parent's live record
\* carrying the capability token, and never on a forged or stale token.
ChildAdmittedByLiveRecord ==
    Owner("C") => (entryLive /\ cap.tok # Forged
                   /\ [pid |-> cap.pid, inc |-> st["C"].csnap.inc, tok |-> cap.tok] \in everRoot)

\* The capability names the process that spawned the child.
DelegatorIsSpawner == Owner("C") => entryParent

\* Root lease and child lease name live owners only while those processes believe they own,
\* or are stale records of dead incarnations.
NoGhostRecord ==
    /\ (rootL # NoRec /\ Live(rootL)) =>
          st[rootL.pid].pc \in {"ck_read", "ck_probe", "owner", "nrel_read", "nrel_probe",
                                "rel_read", "rel_unlink"}
    /\ (childL # NoRec /\ Live(childL)) =>
          st["C"].pc \in {"ck_read", "ck_probe", "owner", "rel_read", "rel_unlink"}

RescueSucceeds == (phase = "rescue") ~> Owner("X")

\* Safety approximation of RescueSucceeds: the lone Rust acquirer never ends an attempt
\* without the lease (it starts each attempt from "idle" with a fresh token).
RescueNeverFails == (phase = "rescue" /\ st["X"].pc = "idle") => st["X"].tok = 0
=============================================================================
