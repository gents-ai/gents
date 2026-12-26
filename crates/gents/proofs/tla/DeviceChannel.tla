---- MODULE DeviceChannel ----
\* lean: DeviceChannel.admit, DeviceChannel.approvalNames
\* crates: gents-shared-home
\* models: DeviceChannel.fresh, DeviceChannel.remembered
EXTENDS LeanDecision_DeviceChannel, Naturals, Sequences

\* Letters to a device R of a shared home over a network that keeps every
\* letter it carried and delivers any of them again at any time. S is a
\* device the home's state lists and writes honest letters; B is listed too
\* and asks R to approve a change that names S, which concerns neither B
\* nor R; M is listed nowhere and writes letters as itself or claiming to be
\* S without S's key. R's clock advances; R acts on a letter `admit`
\* accepts and remembers its nonce while `remembered` keeps it. `fresh` and
\* `remembered` are restated with a window of `Span` ticks.
\*
\* Safeguards, each removed by one constant:
\*   Nonces        R refuses a nonce it remembers; without it, a replay acts again;
\*   Window        R refuses a letter outside the window; without it, a replay
\*                 acts again once its nonce is forgotten;
\*   Named         R approves only a change naming the sender, itself or a listed incumbent nominee;
\*   PersistNonces R persists accepted nonces across process restarts; without
\*                 it, restarting within the freshness window allows a replay.

CONSTANTS Nonces, Window, Named, PersistNonces, Span, MaxTime, MaxNonce, MaxActs

Listed == {"S", "B", "C"}

fresh(written, now) == written + Span >= now /\ now + Span >= written
remembered(accepted, now) == now <= accepted + 2 * Span

VARIABLES net, now, next, seen, acted
vars == <<net, now, next, seen, acted>>

Init ==
  /\ net = {}
  /\ now = 0
  /\ next = 1
  /\ seen = {}
  /\ acted = <<>>

Write(from, signer, ask, holder) ==
  /\ next <= MaxNonce
  /\ net' = net \cup {[from |-> from, signer |-> signer, nonce |-> next,
                       written |-> now, ask |-> ask, holder |-> holder]}
  /\ next' = next + 1
  /\ UNCHANGED <<now, seen, acted>>

Honest == \E ask \in {"standing", "refresh_address", "approve_term", "approve_hybrid_term", "hybrid_route"}, holder \in {"S", "R", "C"} :
            Write("S", "S", ask, holder)
Bystander == \E ask \in {"approve_term", "approve_hybrid_term", "take_over_hybrid", "transport_enrollment", "transport_binding"} :
  Write("B", "B", ask, "S")
Forger == \E from \in {"S", "M"} : Write(from, "M", "approve_term", "R")

Tick ==
  /\ now < MaxTime
  /\ now' = now + 1
  /\ UNCHANGED <<net, next, seen, acted>>

Seen(l) == \E e \in seen : e.from = l.from /\ e.nonce = l.nonce /\ remembered(e.at, now)

NamesDevice(l) ==
  CASE l.ask \in {"approve_term", "approve_hybrid_term"} -> approvalNames(l.holder = l.from, l.holder = "R", l.from = "S", l.holder \in Listed)
    [] l.ask \in {"take_over", "take_over_hybrid", "transport_enrollment", "transport_binding"} -> l.holder = "R"
    [] OTHER -> TRUE

Receive == \E l \in net :
  LET verdict == admit(l.from \in Listed, l.signer = l.from, TRUE,
                       ~Window \/ fresh(l.written, now),
                       Nonces /\ Seen(l),
                       ~Named \/ NamesDevice(l),
                       l.ask)
  IN /\ verdict = "accept"
     /\ Len(acted) < MaxActs
     /\ acted' = Append(acted, l)
     /\ seen' = {e \in seen : remembered(e.at, now)} \cup {[from |-> l.from, nonce |-> l.nonce, at |-> now]}
     /\ UNCHANGED <<net, now, next>>

Restart ==
  /\ seen' = IF PersistNonces THEN {e \in seen : remembered(e.at, now)} ELSE {}
  /\ UNCHANGED <<net, now, next, acted>>

Next == Honest \/ Bystander \/ Forger \/ Tick \/ Receive \/ Restart
Spec == Init /\ [][Next]_vars

\* R acts only on letters a listed device signed.
ActsOnlyGenuine == \A i \in 1..Len(acted) : acted[i].signer = acted[i].from /\ acted[i].from \in Listed
\* R acts on each letter once, however often the network delivers it.
ActsOnce == \A i, j \in 1..Len(acted) : i # j => acted[i] # acted[j]
\* R accepts a term approval or transport request only for the device it concerns.
OnlyNamed == \A i \in 1..Len(acted) : NamesDevice(acted[i])
====
