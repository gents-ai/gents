use crate::identity::IdentityError;
#[cfg(test)]
use std::path::Path;
use uuid::Uuid;

#[derive(Debug)]
pub(crate) enum PrincipalAction {
    Create,
    Missing,
    Invalid,
    Lookup(Uuid),
}

pub(crate) fn principal(create: bool, reference: Option<&[u8]>) -> PrincipalAction {
    match reference {
        None if create => PrincipalAction::Create,
        None => PrincipalAction::Missing,
        Some(bytes) => match Uuid::from_slice(bytes) {
            Ok(id) => PrincipalAction::Lookup(id),
            Err(_) => PrincipalAction::Invalid,
        },
    }
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Publication {
    Retain,
    Adopt,
    Rollback,
    RetainOnError,
}

pub(crate) fn publication(result: &Result<bool, IdentityError>) -> Publication {
    match result {
        Ok(true) => Publication::Retain,
        Ok(false) => Publication::Adopt,
        Err(IdentityError::SyncPublishedKey { .. }) => Publication::RetainOnError,
        Err(_) => Publication::Rollback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families;

    #[derive(Debug, serde::Serialize)]
    #[serde(rename_all = "snake_case")]
    enum Decision {
        Create,
        Missing,
        Invalid,
        Lookup,
    }

    #[test]
    fn principal_custody_matches_the_model() {
        families::store_key_custody_principal::replay::<Decision>(|input| {
            let bytes = if input.valid {
                vec![0; 16]
            } else {
                vec![0; 32]
            };
            match principal(input.create, input.present.then_some(bytes.as_slice())) {
                PrincipalAction::Create => Decision::Create,
                PrincipalAction::Missing => Decision::Missing,
                PrincipalAction::Invalid => Decision::Invalid,
                PrincipalAction::Lookup(id) => {
                    assert_eq!(id.as_bytes(), bytes.as_slice());
                    Decision::Lookup
                }
            }
        });
        families::store_key_custody_publication::replay::<Publication>(|input| {
            let result = match (input.published, input.failed) {
                (true, true) => Err(IdentityError::SyncPublishedKey {
                    path: Path::new("principal").to_owned(),
                    source: std::io::Error::other("directory sync failed"),
                }),
                (false, true) => Err(IdentityError::PersistKey {
                    path: Path::new("principal").to_owned(),
                    source: std::io::Error::other("publication failed"),
                }),
                (published, false) => Ok(published),
            };
            publication(&result)
        });
    }
}
