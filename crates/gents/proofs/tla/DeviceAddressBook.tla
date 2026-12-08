---- MODULE DeviceAddressBook ----
\* lean: DeviceList.acceptsRelayedAddress
\* crates: gents-store, gents-p2p
EXTENDS LeanDecision_DeviceList, Naturals

\* The address books of a shared home's devices. A is the active device and
\* keeps its address; the backups B1 and B2 move, each to a new address its
\* own clock numbers (`own`). A device reaches another only at the address
\* it holds of it (`book`, 0 for none), and asks every device it reaches,
\* again and again, to refresh its address. The device asked keeps the
\* asker's own address at its written time and answers with every address it
\* holds, each at the time its device wrote it. The network keeps every
\* answer and delivers any of them again, late and in any order. U is a key
\* A's book still holds and the home's state no longer lists; A relays it
\* like any other address. Every address names a transport peer (`peer`); a
\* device's own address names itself, and an answer may also name, for a
\* device, a later address at another transport peer.
\*
\* Safeguards, each removed by one constant:
\*   Relay       an answer carries the addresses the device asked holds;
\*               without it, two backups that both moved never find each other;
\*   Newer       a relayed address is kept only when written later than the
\*               one held; without it, a late answer brings a stale one back;
\*   Listed      a relayed address is kept only for a key the state lists;
\*               without it, U reaches the backups;
\*   SamePeer    a relayed address is kept only at the transport peer of the
\*               address held; without it, a device is held at another peer.

CONSTANTS Relay, Newer, Listed, SamePeer, MaxMoves

Devices == {"A", "B1", "B2"}
Backups == {"B1", "B2"}
Keys == Devices \cup {"U"}

VARIABLES own, book, peer, net
vars == <<own, book, peer, net>>

Init ==
  /\ own = [d \in Devices |-> 1]
  /\ book = [d \in Devices |-> [k \in Keys |->
               IF k = d THEN 0
               ELSE IF k = "U" THEN (IF d = "A" THEN 1 ELSE 0)
               ELSE 1]]
  /\ peer = [d \in Devices |-> [k \in Keys |-> k]]
  /\ net = {}

Move(d) ==
  /\ d \in Backups
  /\ own[d] < MaxMoves
  /\ own' = [own EXCEPT ![d] = own[d] + 1]
  /\ UNCHANGED <<book, peer, net>>

Reaches(d, p) == d # p /\ book[d][p] = own[p] /\ peer[d][p] = p

\* The book `p` answers `d` with: the addresses it holds of the others, each
\* with the transport peer it names.
Answer(d, p) ==
  [written |-> [k \in Keys |-> IF Relay /\ k # d THEN book[p][k] ELSE 0],
   at |-> peer[p]]

Keeps(d, k, written, at) ==
  /\ k # d
  /\ written > 0
  /\ acceptsRelayedAddress(~Listed \/ k \in Devices,
                           ~SamePeer \/ book[d][k] = 0 \/ at = peer[d][k],
                           ~Newer \/ written > book[d][k])

Taken(d, answer) ==
  [k \in Keys |-> IF Keeps(d, k, answer.written[k], answer.at[k]) THEN answer.written[k] ELSE book[d][k]]

TakenPeers(d, answer) ==
  [k \in Keys |-> IF Keeps(d, k, answer.written[k], answer.at[k]) THEN answer.at[k] ELSE peer[d][k]]

Take(d, answer) ==
  /\ book' = [book EXCEPT ![d] = Taken(d, answer)]
  /\ peer' = [peer EXCEPT ![d] = TakenPeers(d, answer)]

\* `d` asks `p` to refresh `d`'s address; `p` keeps it when it is newer, as
\* the refresh from the device itself, and `d` takes the answer. The
\* network keeps the answer to deliver again.
Ask(d, p) ==
  LET answer == Answer(d, p)
      refreshed == own[d] > book[p][d]
  IN
  /\ Reaches(d, p)
  /\ book' = [book EXCEPT ![p][d] = IF refreshed THEN own[d] ELSE book[p][d],
                           ![d] = Taken(d, answer)]
  /\ peer' = [peer EXCEPT ![p][d] = IF refreshed THEN d ELSE peer[p][d],
                           ![d] = TakenPeers(d, answer)]
  /\ net' = net \cup {[to |-> d, book |-> answer]}
  /\ UNCHANGED own

\* The network delivers an answer it carried again.
Redeliver == \E answer \in net :
  /\ Take(answer.to, answer.book)
  /\ UNCHANGED <<own, net>>

\* An answer names, for the device `k`, a later address at the transport
\* peer `q` of another device.
Misnamed == \E d \in Devices, k \in Devices, q \in Devices :
  /\ d # k
  /\ q # k
  /\ book[d][k] < MaxMoves
  /\ Take(d, [written |-> [x \in Keys |-> IF x = k THEN book[d][k] + 1 ELSE 0],
              at |-> [x \in Keys |-> IF x = k THEN q ELSE peer[d][x]]])
  /\ UNCHANGED <<own, net>>

Next ==
  \/ \E d \in Devices : Move(d)
  \/ \E d, p \in Devices : Ask(d, p)
  \/ Redeliver
  \/ Misnamed

Spec == Init /\ [][Next]_vars /\ \A d, p \in Devices : WF_vars(Ask(d, p))

\* A key the state does not list is never stored by a device that never held it.
NeverStoresUnlisted == \A d \in Backups : book[d]["U"] = 0

\* A device is only ever held at its own transport peer.
NeverAnotherPeer == \A d \in Devices, k \in Keys : peer[d][k] = k

\* A held address only ever moves to a later one.
NeverStale == [][\A d \in Devices, k \in Keys : book'[d][k] >= book[d][k]]_vars

\* Once the backups stop moving, every device holds every other's address.
FindEachOther == <>[](\A d, p \in Devices : d # p => book[d][p] = own[p])
====
