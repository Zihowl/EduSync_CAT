use std::sync::Arc;

use async_graphql::{Context, Object};

use crate::{
    adapters::{
        auth::middleware::require_auth,
        graphql::{schema::to_gql_error, types::user_backup_type::UserBackupType},
    },
    domain::ports::user_backup_repository::UserBackupRepository,
};

#[derive(Default)]
pub struct BackupMutation;

const MAX_BACKUP_CIPHERTEXT_BYTES: usize = 10 * 1024 * 1024;

#[Object]
impl BackupMutation {
    /// Sube (crea o reemplaza) el respaldo cifrado del usuario autenticado.
    #[graphql(name = "uploadBackup")]
    async fn upload_backup(
        &self,
        ctx: &Context<'_>,
        ciphertext: String,
    ) -> async_graphql::Result<UserBackupType> {
        let user = require_auth(ctx)?;
        if ciphertext.trim().is_empty() {
            return Err(async_graphql::Error::new("El respaldo no puede estar vacío"));
        }
        if ciphertext.len() > MAX_BACKUP_CIPHERTEXT_BYTES {
            return Err(async_graphql::Error::new(
                "El respaldo excede el tamaño máximo permitido (10 MB)",
            ));
        }
        let repo = ctx.data::<Arc<dyn UserBackupRepository>>()?;
        repo.upsert(user.user_id, &ciphertext)
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::auth::middleware::AuthUser;
    use crate::domain::errors::DomainError;
    use crate::domain::models::user_backup::UserBackup;
    use async_graphql::{EmptySubscription, Object, Request, Schema};
    use async_trait::async_trait;
    use uuid::Uuid;

    struct DummyQuery;
    #[Object]
    impl DummyQuery {
        async fn ok(&self) -> bool {
            true
        }
    }

    struct StubBackupRepo;
    #[async_trait]
    impl UserBackupRepository for StubBackupRepo {
        async fn find_by_user(&self, _user_id: Uuid) -> Result<Option<UserBackup>, DomainError> {
            Ok(None)
        }
        async fn upsert(&self, user_id: Uuid, ciphertext: &str) -> Result<UserBackup, DomainError> {
            Ok(UserBackup {
                user_id,
                ciphertext: ciphertext.to_string(),
                updated_at: chrono::Utc::now(),
            })
        }
    }

    #[tokio::test]
    async fn upload_backup_rejects_oversized_ciphertext() {
        let repo: Arc<dyn UserBackupRepository> = Arc::new(StubBackupRepo);
        let schema = Schema::build(DummyQuery, BackupMutation::default(), EmptySubscription)
            .data(repo)
            .finish();
        let user = AuthUser {
            user_id: Uuid::new_v4(),
            email: "u@example.com".into(),
            role: "STUDENT".into(),
            scope: None,
            issued_at: 1,
            token_version: 1,
        };
        let huge = "a".repeat(MAX_BACKUP_CIPHERTEXT_BYTES + 1);
        let req = Request::new(format!(
            "mutation {{ uploadBackup(ciphertext: \"{huge}\") {{ updatedAt }} }}"
        ))
        .data(user);
        let res = schema.execute(req).await;
        assert!(res
            .errors
            .iter()
            .any(|e| e.message.contains("tamaño máximo permitido")));
    }
}
