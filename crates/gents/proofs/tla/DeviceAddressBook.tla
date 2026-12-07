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
\* like any other address.
\*
\* Safeguards, each removed by one constant:
\*   Relay       an answer carries the addresses the device asked holds;
\*               without it, two backups that both moved never find each other;
\*   Newer       a relayed address is kept only when written later than the
\*               one held; without it, a late answer brings a stale one back;
\*   Listed      a relayed address is kept only for a key the state lists;
\*               without it, U reaches the backups.

CONSTANTS Relay, Newer, Listed, MaxMoves

Devices == {"A", "B1", "B2"}
Backups == {"B1", "B2"}
Keys == Devices \cup {"U"}

VARIABLES own, book, net
vars == <<own, book, net>>

Init ==
  /\ own = [d \in Devices |-> 1]
  /\ book = [d \in Devices |-> [k \in Keys |->
               IF k = d THEN 0
               ELSE IF k = "U" THEN (IF d = "A" THEN 1 ELSE 0)
               ELSE 1]]
  /\ net = {}

Move(d) ==
  /\ d \in Backups
  /\ own[d] < MaxMoves
  /\ own' = [own EXCEPT ![d] = own[d] + 1]
  /\ UNCHANGED <<book, net>>

Reaches(d, p) == d # p /\ book[d][p] = own[p]

\* The book `p` answers `d` with: the addresses it holds of the others.
Answer(d, p) == [k \in Keys |-> IF Relay /\ k # d THEN book[p][k] ELSE 0]

Keeps(d, k, written) ==
  /\ k # d
  /\ written > 0
  /\ acceptsRelayedAddress(~Listed \/ k \in Devices, TRUE, ~Newer \/ written > book[d][k])

Taken(d, answer) == [k \in Keys |-> IF Keeps(d, k, answer[k]) THEN answer[k] ELSE book[d][k]]

\* `d` asks `p` to refresh `d`'s address; `p` keeps it when it is newer, as
\* the refresh from the device itself, and `d` takes the answer. The
\* network keeps the answer to deliver again.
Ask(d, p) ==
  LET answer == Answer(d, p) IN
  /\ Reaches(d, p)
  /\ book' = [book EXCEPT ![p][d] = IF own[d] > book[p][d] THEN own[d] ELSE book[p][d],
                           ![d] = Taken(d, answer)]
  /\ net' = net \cup {[to |-> d, book |-> answer]}
  /\ UNCHANGED own

\* The network delivers an answer it carried again.
Redeliver == \E answer \in net :
  /\ book' = [book EXCEPT ![answer.to] = Taken(answer.to, answer.book)]
  /\ UNCHANGED <<own, net>>

Next ==
  \/ \E d \in Devices : Move(d)
  \/ \E d, p \in Devices : Ask(d, p)
  \/ Redeliver

Spec == Init /\ [][Next]_vars /\ \A d, p \in Devices : WF_vars(Ask(d, p))

\* A key the state does not list is never stored by a device that never held it.
NeverStoresUnlisted == \A d \in Backups : book[d]["U"] = 0

\* A held address only ever moves to a later one.
NeverStale == [][\A d \in Devices, k \in Keys : book'[d][k] >= book[d][k]]_vars

\* Once the backups stop moving, every device holds every other's address.
FindEachOther == <>[](\A d, p \in Devices : d # p => book[d][p] = own[p])
====
