---- MODULE PairedHomeStartup ----
\* lean: none
\* crates: gents-host, gents-cli
\* A paired device can serve Vera before the operator configures its local
\* agent. The device can take over Vera independently of that configuration.

CONSTANTS RequireVerifiedNode, RequireLocalAgent, AllowVeraWithoutAgent
VARIABLES phase, verified, active, ownConfig, peerConfig
vars == <<phase, verified, active, ownConfig, peerConfig>>

Init ==
    /\ phase = "installed"
    /\ verified = FALSE
    /\ active = FALSE
    /\ ownConfig = FALSE
    /\ peerConfig = FALSE

Restore ==
    /\ phase = "installed"
    /\ phase' = "verified"
    /\ verified' = TRUE
    /\ UNCHANGED <<active, ownConfig, peerConfig>>

ConfigureLocal ==
    /\ phase \in {"verified", "vera"}
    /\ ~ownConfig
    /\ ownConfig' = TRUE
    /\ UNCHANGED <<phase, verified, active, peerConfig>>

ObservePeerConfig ==
    /\ ~peerConfig
    /\ peerConfig' = TRUE
    /\ UNCHANGED <<phase, verified, active, ownConfig>>

ServeVera ==
    /\ (phase = "verified" \/ (phase = "installed" /\ ~RequireVerifiedNode))
    /\ (AllowVeraWithoutAgent \/ ownConfig)
    /\ phase' = "vera"
    /\ UNCHANGED <<verified, active, ownConfig, peerConfig>>

TakeOver ==
    /\ phase \in {"vera", "agent"}
    /\ ~active
    /\ active' = TRUE
    /\ UNCHANGED <<phase, verified, ownConfig, peerConfig>>

StartAgent ==
    /\ phase = "vera"
    /\ (ownConfig \/ (~RequireLocalAgent /\ peerConfig))
    /\ phase' = "agent"
    /\ UNCHANGED <<verified, active, ownConfig, peerConfig>>

Restart ==
    /\ phase # "installed"
    /\ phase' = "installed"
    /\ verified' = FALSE
    /\ UNCHANGED <<active, ownConfig, peerConfig>>

Next == Restore \/ ConfigureLocal \/ ObservePeerConfig \/ ServeVera
        \/ TakeOver \/ StartAgent \/ Restart
Spec == Init /\ [][Next]_vars

VeraRequiresVerifiedNode == phase \in {"vera", "agent"} => verified
AgentRequiresLocalConfiguration == phase = "agent" => ownConfig
VerifiedHomeCanServeWithoutAgent == phase = "verified" => ENABLED ServeVera
ServingBackupCanTakeOver == (phase = "vera" /\ ~active) => ENABLED TakeOver
====
