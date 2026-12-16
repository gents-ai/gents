use anyhow::Result;

use super::store::ClientJournalStore;

pub mod goal;
pub mod publication;

pub fn require_client_signer(store: &ClientJournalStore, client: &str) -> Result<()> {
    anyhow::ensure!(
        !client.is_empty() && store.client_did() == client,
        "client journal actor differs from the local client signer"
    );
    Ok(())
}

#[cfg(test)]
mod signer_tests {
    use super::require_client_signer;
    use crate::client_journal::store::ClientJournalStore;
    use crate::identity::NodeIdentity as _;

    /// `Identity.ClientAgentJournal.privatePolicy`: only the local client key
    /// may write its private journal.
    #[nuclei::test]
    async fn client_journal_refuses_a_different_local_signer() {
        let home = tempfile::tempdir().unwrap();
        let client =
            crate::identity::KeyIdentity::load_or_create(home.path().join("client.key"), None)
                .unwrap();
        let other =
            crate::identity::KeyIdentity::load_or_create(home.path().join("other.key"), None)
                .unwrap();
        let store = ClientJournalStore::open_ephemeral(&home.path().join("journal"), client.did())
            .await
            .unwrap();
        let cases = nuclei::task::spawn_blocking(|| {
            gents_lean_vocab::families::client_agent_journal_local_signer::cases()
        })
        .join()
        .await
        .unwrap();
        for case in cases {
            let actor = match case.input.role.as_str() {
                "client" => client.did(),
                "other" => other.did(),
                "empty" => "",
                role => panic!("unknown modeled signer {role}"),
            };
            case.check(require_client_signer(&store, actor).is_ok());
        }
        store.close().await;
    }
}
