----------------------------- MODULE ClientSync -----------------------------
(***************************************************************************)
(* How a cosigner device's local view of one multisig account follows the  *)
(* chain and Guardian, for the Rust SDK (crates/miden-multisig-client) and *)
(* the TypeScript SDK (packages/miden-multisig-client). Two devices, one   *)
(* per SDK, propose and execute against Guardian (candidate mode, queue    *)
(* depth 1) and a private account on chain, whose node accepts a submitted *)
(* transaction into its mempool and later either includes it or drops it  *)
(* (expired, or evicted with a dropped dependency).                        *)
(*                                                                         *)
(* A state is an index into `st`; its commitment is the index. One step is *)
(* one SDK call's decision or one server or node step.                     *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    MaxStates,   \* bound on distinct account states built
    MaxNonce,    \* bound on any state's nonce
    MaxDrops,    \* bound on transactions the node drops
    Expiring,    \* config proposals set an approval expiration (TRUE) or none do
    Mutation     \* "none", or a variant (SKILL.md)

Devices == {"rust", "ts"}

VARIABLES
    st,        \* every state built: [n |-> nonce, p |-> parent, c |-> signer config, k |-> kind,
               \*                      e |-> its transaction carries an expiration]
    chain,     \* states included on chain, oldest first
    mempool,   \* states whose transaction the node accepted but has not included
    drops,     \* transactions dropped so far
    stored,    \* Guardian's canonical state
    cand,      \* Guardian's queued candidate, or 0
    retained,  \* candidates Guardian retired but may still promote (Retained)
    props,     \* proposals Guardian holds: [post, base] (base: the state Guardian pinned it to)
    local,     \* per device: the state in its local store
    tracked,   \* per device: miden-client holds a transaction record for `local`
    cfg,       \* per device: the signer config the SDK caches (TS) or derives (Rust)
    inserted,  \* per device: `local`'s record was inserted for a GUARDIAN execution, which
               \* miden-client never undoes on its own
    staleUse   \* a TS decision read a cached signer config the local state no longer has

vars == <<st, chain, mempool, drops, stored, cand, props, local, tracked, cfg, staleUse,
          retained, inserted>>

ChainHead == chain[Len(chain)]
InChain(s) == \E i \in 1..Len(chain) : chain[i] = s
Nonce(s) == st[s].n
Cfg(s) == st[s].c
CanGrow(parent) == Len(st) < MaxStates /\ Nonce(parent) < MaxNonce

Init ==
    /\ st = <<[n |-> 0, p |-> 0, c |-> 0, k |-> "plain", e |-> FALSE]>>
    /\ chain = <<1>>
    /\ mempool = {}
    /\ drops = 0
    /\ stored = 1
    /\ cand = 0
    /\ props = {}
    /\ local = [d \in Devices |-> 1]
    /\ tracked = [d \in Devices |-> FALSE]
    /\ cfg = [d \in Devices |-> 0]
    /\ staleUse = FALSE
    /\ retained = {}
    /\ inserted = [d \in Devices |-> FALSE]

(***************************************************************************)
(* Sync from Guardian. Rust client/account.rs sync_from_guardian_internal; *)
(* TS multisig.ts syncState with state/adopt.ts isSafeToAdoptGuardianState. *)
(* Both adopt Guardian's state when it is ahead of local and is the        *)
(* chain's (the account is deployed, so a missing chain commitment never  *)
(* arises here). Rust also rolls back a local state whose transaction will *)
(* not land (local_state_abandoned): the node no longer has it pending     *)
(* (UntrackedSubmission::dropped_at, miden-client's own discard rule:      *)
(* expired, or pending for tx_discard_delta blocks), Guardian not ahead,   *)
(* the chain at Guardian's state, and no pending miden-client record (a    *)
(* recorded transaction is miden-client's to undo). A transaction without  *)
(* an expiration is dropped only by the stale window, a heuristic, so it   *)
(* also needs Guardian not to hold local as a candidate or retained delta  *)
(* (delta_may_still_land_as); an expired one is proof and skips Guardian.  *)
(* The model reads the node's mempool, so both drops are exact here; the   *)
(* split checks that skipping Guardian on expiry keeps the properties.     *)
(* TS never needs it: its transactions are recorded. m1 drops the          *)
(* rollback; m3 takes Guardian's word alone that local will not land.      *)
(***************************************************************************)
GuardianAdopts(d) ==
    \/ /\ Nonce(stored) > Nonce(local[d])
       /\ ChainHead = stored
    \/ /\ d = "rust"
       /\ Mutation # "m1"
       /\ Nonce(stored) <= Nonce(local[d])
       /\ stored # local[d]
       /\ ChainHead = stored
       /\ ~st[local[d]].e => (cand # local[d] /\ local[d] \notin retained)
       /\ (Mutation # "m3" => local[d] \notin mempool)
       /\ (tracked[d] => InChain(local[d]))

SyncGuardian(d) ==
    /\ GuardianAdopts(d)
    /\ local' = [local EXCEPT ![d] = stored]
    /\ tracked' = [tracked EXCEPT ![d] = FALSE]
    /\ cfg' = [cfg EXCEPT ![d] = Cfg(stored)]
    /\ inserted' = [inserted EXCEPT ![d] = FALSE]
    /\ UNCHANGED <<retained, st, chain, mempool, drops, stored, cand, props, staleUse>>

(* syncState's other outcomes still refresh the TS config cache from the   *)
(* local state (refreshConfigFromAccount); Rust derives it on every read.  *)
RefreshConfig(d) ==
    /\ cfg[d] # Cfg(local[d])
    /\ cfg' = [cfg EXCEPT ![d] = Cfg(local[d])]
    /\ UNCHANGED <<inserted, retained, st, chain, mempool, drops, stored, cand, props, local, tracked, staleUse>>

(***************************************************************************)
(* Chain sync (miden-client sync_state, both SDKs). miden-client undoes    *)
(* the local state of a transaction it holds a record of once the node    *)
(* discards it (sqlite store undo_account_state). It holds a record only   *)
(* for transactions applied through it: TS submission.apply(), Rust        *)
(* submit_transaction_at_tip / apply_transaction_update. Rust membership,  *)
(* threshold and switch transactions are written with add_or_update_account*)
(* instead (helpers.rs finalize_transaction, rebuilds_local_state_from_delta)*)
(* and leave no record. The account is private: chain sync never installs *)
(* a state.                                                                *)
(***************************************************************************)
SyncChainUndo(d) ==
    /\ tracked[d]
    /\ ~inserted[d]
    /\ local[d] \notin mempool
    /\ ~InChain(local[d])
    /\ local' = [local EXCEPT ![d] = st[local[d]].p]
    /\ tracked' = [tracked EXCEPT ![d] = FALSE]
    /\ UNCHANGED <<inserted, retained, st, chain, mempool, drops, stored, cand, props, cfg, staleUse>>

(***************************************************************************)
(* Proposal creation: summary built on the device's local state, nonce     *)
(* label local + 1, recorded by Guardian against its tail (the stored      *)
(* state at depth 1; refused while a candidate is queued). "config" kind   *)
(* changes the signer config (add/remove signer, threshold). A proposal   *)
(* may set an approval expiration (ProposalOptions::approval_expiration_   *)
(* delta, TS approvalExpirationDelta), which becomes its transaction's     *)
(* expiration. Only a config transaction can be rolled back (the Rust SDK *)
(* records every other one), so only a config proposal carries it, and a  *)
(* cell sets it for all of them (Expiring) rather than branching per      *)
(* proposal, which multiplies the state space.                            *)
(***************************************************************************)
Propose(d) ==
    /\ cand = 0
    /\ CanGrow(local[d])
    /\ \E kind \in {"plain", "config"} :
         /\ st' = Append(st, [n |-> Nonce(local[d]) + 1, p |-> local[d],
                              c |-> IF kind = "config" THEN 1 - Cfg(local[d]) ELSE Cfg(local[d]),
                              k |-> kind, e |-> kind = "config" /\ Expiring])
         /\ props' = props \cup {[post |-> Len(st'), base |-> stored]}
    /\ UNCHANGED <<inserted, retained, chain, mempool, drops, stored, cand, local, tracked, cfg, staleUse>>

(***************************************************************************)
(* Execution. The summary binding re-executes against the local state, so *)
(* a proposal executes only from the state it was built on.               *)
(*  Rust (client/proposals.rs execute_proposal): sync first (the guard     *)
(*  below is evaluated on the synced view by the separate sync steps),    *)
(*  refuse a nonce not above local or a pinned base other than local     *)
(*  (ProposalBaseMismatch), push_delta with prev = local                 *)
(*  (helpers.rs get_guardian_ack_signature), then finalize_transaction.  *)
(*  TS (multisig.ts prepareProposalExecution / executeProposal): refuse   *)
(*  unless local is the pinned base (assertExecutesOnPinnedBase), readiness*)
(*  from the cached config, push the server's delta, submit and apply.    *)
(*  The TS readiness check reads the signer config from the store record  *)
(*  it reads for the pinned-base check (refreshConfigFromAccount), as do  *)
(*  membership proposals and registration (refreshConfigFromStore). m2    *)
(*  reads the cached config instead.                                       *)
(* Guardian admits the delta as a candidate only on its stored state with *)
(* the queue empty; the node takes the transaction into its mempool.     *)
(***************************************************************************)
Execute(d) ==
    /\ \E p \in props :
         /\ st[p.post].p = local[d]
         /\ Nonce(p.post) > Nonce(local[d])
         /\ p.base = local[d]
         /\ local[d] = stored
         /\ cand = 0
         /\ cand' = p.post
         /\ mempool' = mempool \cup {p.post}
         /\ local' = [local EXCEPT ![d] = p.post]
         /\ tracked' = [tracked EXCEPT ![d] = ~(d = "rust" /\ st[p.post].k = "config")]
         /\ LET used == IF d = "ts" /\ Mutation = "m2" THEN cfg[d] ELSE Cfg(local[d])
            IN /\ cfg' = [cfg EXCEPT ![d] = IF d = "rust" THEN Cfg(p.post) ELSE used]
               /\ staleUse' = (staleUse \/ (d = "ts" /\ used # Cfg(local[d])))
    /\ inserted' = [inserted EXCEPT ![d] = FALSE]
    /\ UNCHANGED <<retained, st, chain, drops, stored, props>>

(***************************************************************************)
(* GUARDIAN execution (Rust client/guardian_execution.rs                   *)
(* request_guardian_execution, TS multisig.ts requestGuardianExecution):   *)
(* GUARDIAN submits the proposal's transaction. The TS device records it   *)
(* as pending (multisig/pendingExecution.ts record) when its local state   *)
(* is the pinned base. The Rust device, on the Miden 1.0 line, records     *)
(* nothing: its local state moves only when a later sync adopts it.        *)
(* miden-client holds the TS record but never                              *)
(* undoes it on its own: it never submitted it, and from 0.19.2 never      *)
(* discards it as stale. A request whose outcome is in doubt keeps the     *)
(* record; whether to give up on an execution GUARDIAN never started is    *)
(* the app's call, so only started executions are modeled.                 *)
(***************************************************************************)
GuardianExecute(d) ==
    /\ \E p \in props :
         /\ st[p.post].p = local[d]
         /\ Nonce(p.post) > Nonce(local[d])
         /\ p.base = local[d]
         /\ local[d] = stored
         /\ cand = 0
         /\ cand' = p.post
         /\ mempool' = mempool \cup {p.post}
         /\ IF d = "ts"
            THEN /\ local' = [local EXCEPT ![d] = p.post]
                 /\ cfg' = [cfg EXCEPT ![d] = Cfg(p.post)]
            ELSE UNCHANGED <<local, cfg>>
    /\ tracked' = [tracked EXCEPT ![d] = (d = "ts") \/ tracked[d]]
    /\ inserted' = [inserted EXCEPT ![d] = (d = "ts")]
    /\ UNCHANGED <<retained, st, chain, drops, stored, props, staleUse>>

(***************************************************************************)
(* Settling a superseded pending transaction, part of each TS sync         *)
(* (pendingExecution.ts settleSuperseded from syncState and client.ts      *)
(* load). The Rust device records no GUARDIAN execution on the Miden 1.0   *)
(* line and has no such step. Once the chain holds GUARDIAN's              *)
(* canonical state at another commitment and a nonce at or above local's, *)
(* the pending record that leaves the account at local is settled: ahead   *)
(* of it the chain is synced first, which commits a record that landed;    *)
(* otherwise, and at the same nonce, it is rolled back. m4 rolls back      *)
(* without the chain sync.                                                 *)
(***************************************************************************)
Settle(d) ==
    /\ d = "ts"
    /\ tracked[d]
    /\ ChainHead = stored
    /\ stored # local[d]
    /\ Nonce(stored) >= Nonce(local[d])
    /\ IF Nonce(stored) > Nonce(local[d]) /\ InChain(local[d]) /\ Mutation # "m4"
       THEN local' = local
       ELSE local' = [local EXCEPT ![d] = st[local[d]].p]
    /\ tracked' = [tracked EXCEPT ![d] = FALSE]
    /\ inserted' = [inserted EXCEPT ![d] = FALSE]
    /\ UNCHANGED <<retained, st, chain, mempool, drops, stored, cand, props, cfg, staleUse>>

(* waitForGuardianExecution (through discardFailedExecution), TS only: the *)
(* Rust device has no record to roll back. It rolls back the record        *)
(* once GUARDIAN reports failed the attempt the request was answered with, *)
(* or a later one; a request answered with no attempt leaves the record.   *)
(* GUARDIAN reports an attempt failed only once its transaction can no     *)
(* longer land (an assumption about the server), and the attempt check     *)
(* keeps an earlier attempt's failure from standing in for it.             *)
WaitDiscards(d) ==
    /\ d = "ts"
    /\ inserted[d]
    /\ local[d] \notin mempool
    /\ ~InChain(local[d])
    /\ local' = [local EXCEPT ![d] = st[local[d]].p]
    /\ tracked' = [tracked EXCEPT ![d] = FALSE]
    /\ inserted' = [inserted EXCEPT ![d] = FALSE]
    /\ UNCHANGED <<retained, st, chain, mempool, drops, stored, cand, props, cfg, staleUse>>

(***************************************************************************)
(* The node: include a pending transaction built on the chain head, or     *)
(* drop one. Guardian: promote the candidate once the chain holds it,      *)
(* retire it once it can never land.                                       *)
(***************************************************************************)
Land ==
    /\ \E s \in mempool :
         /\ st[s].p = ChainHead
         /\ chain' = Append(chain, s)
         /\ mempool' = mempool \ {s}
    /\ UNCHANGED <<inserted, retained, st, drops, stored, cand, props, local, tracked, cfg, staleUse>>

Drop ==
    /\ drops < MaxDrops
    /\ \E s \in mempool :
         /\ mempool' = mempool \ {s}
         /\ drops' = drops + 1
    /\ UNCHANGED <<inserted, retained, st, chain, stored, cand, props, local, tracked, cfg, staleUse>>

Promote ==
    /\ cand # 0
    /\ ChainHead = cand
    /\ st[cand].p = stored
    /\ stored' = cand
    /\ cand' = 0
    /\ UNCHANGED <<inserted, retained, st, chain, mempool, drops, props, local, tracked, cfg, staleUse>>

Retire ==
    /\ cand # 0
    /\ ~InChain(cand)
    /\ cand' = 0
    /\ retained' = retained \cup {cand}
    /\ UNCHANGED <<inserted, st, chain, mempool, drops, stored, props, local, tracked, cfg, staleUse>>

(* jobs/canonicalization/reconciliation.rs: a retained delta whose state   *)
(* is the chain head is promoted from the stored base.                     *)
ReconcilePromote ==
    /\ \E r \in retained :
         /\ ChainHead = r
         /\ st[r].p = stored
         /\ stored' = r
         /\ retained' = retained \ {r}
    /\ UNCHANGED <<inserted, st, chain, mempool, drops, cand, props, local, tracked, cfg, staleUse>>

(* retained_ttl_seconds: a retained delta whose transaction is gone ages   *)
(* out. FairSpec assumes this of the server.                               *)
Expire ==
    /\ \E r \in retained :
         /\ r \notin mempool
         /\ ~InChain(r)
         /\ retained' = retained \ {r}
    /\ UNCHANGED <<inserted, st, chain, mempool, drops, stored, cand, props, local, tracked, cfg, staleUse>>

(* What the server can also do: drop a delta whose transaction the node    *)
(* still has pending. Reconciliation expires a retained row past           *)
(* retained_ttl_seconds without looking at the node (reconciliation.rs     *)
(* reconcile_expired), and with retention disabled a give-up candidate is  *)
(* deleted outright (Retire then Forget). Guardian then answers not-found  *)
(* for a transaction that may still land. Spec includes it, so the safety  *)
(* cells hold without trusting Guardian's absence; FairSpec leaves it out, *)
(* because a forgotten transaction that lands leaves Guardian behind the   *)
(* chain, a server-side gap no client sync can close.                      *)
Forget ==
    /\ \E r \in retained : retained' = retained \ {r}
    /\ UNCHANGED <<inserted, st, chain, mempool, drops, stored, cand, props, local, tracked, cfg, staleUse>>

Core ==
    \/ \E d \in Devices :
         \/ SyncGuardian(d) \/ RefreshConfig(d) \/ SyncChainUndo(d)
         \/ Propose(d) \/ Execute(d)
         \/ GuardianExecute(d) \/ Settle(d) \/ WaitDiscards(d)
    \/ Land \/ Drop \/ Promote \/ Retire \/ ReconcilePromote \/ Expire

Next == Core \/ Forget

Spec == Init /\ [][Next]_vars

(* The server, the node and each device's syncs keep running; nobody owes  *)
(* a proposal or an execution. Guardian forgets only what the node dropped. *)
FairSpec ==
    /\ Init /\ [][Core]_vars
    /\ WF_vars(Land) /\ WF_vars(Promote) /\ WF_vars(Retire)
    /\ WF_vars(ReconcilePromote) /\ WF_vars(Expire)
    /\ \A d \in Devices :
         WF_vars(SyncGuardian(d)) /\ WF_vars(RefreshConfig(d)) /\ WF_vars(SyncChainUndo(d))
         /\ WF_vars(Settle(d)) /\ WF_vars(WaitDiscards(d))

(***************************************************************************)
(* Properties                                                              *)
(***************************************************************************)

(* Once nothing is pending at the node, every device's local state ends up *)
(* the chain's: a device never stays on a state that did not land.         *)
DeviceConverges ==
    \A d \in Devices : <>[](mempool = {}) => <>[](local[d] = ChainHead)

(* A device's local state is always one the chain holds, or one whose      *)
(* transaction the node still has pending.                                 *)
LocalIsReal == \A d \in Devices : InChain(local[d]) \/ local[d] \in mempool

(* No TS decision reads a cached signer config the local state lost.       *)
ConfigFresh == ~staleUse

(* A sync never rolls a device back from a transaction the node still has *)
(* pending: if it then landed, the device would already have built on the  *)
(* older base and forked against it.                                       *)
NeverRollsBackPending ==
    [][\A d \in Devices :
         (/\ local'[d] # local[d]
          /\ local'[d] = stored
          /\ st[local'[d]].n <= st[local[d]].n) => local[d] \notin mempool]_vars

(* A transaction the node could still include: pending, and the chain not  *)
(* yet past its nonce (the chain only grows).                              *)
MayLand(s) == s \in mempool /\ Nonce(s) > Nonce(ChainHead)

(* No rollback to a parent discards a transaction that landed or may land: *)
(* the device would drop changes the chain holds or is about to.          *)
NeverDiscardsLandable ==
    [][\A d \in Devices :
         (/\ local'[d] # local[d]
          /\ local'[d] = st[local[d]].p) => (~InChain(local[d]) /\ ~MayLand(local[d]))]_vars

=============================================================================
