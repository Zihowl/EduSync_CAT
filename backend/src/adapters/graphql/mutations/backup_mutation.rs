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
