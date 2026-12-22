use std::sync::Arc;

use async_graphql::{Context, Object};
use uuid::Uuid;

use crate::{
    adapters::{
        auth::middleware::require_auth,
        graphql::{
            inputs::user_file_input::UploadFileInput, schema::to_gql_error,
            types::user_file_type::UserFileType,
        },
    },
    domain::ports::user_file_repository::UserFileRepository,
};

#[derive(Default)]
pub struct FileMutation;

const MAX_USER_FILE_CIPHERTEXT_BYTES: usize = 10 * 1024 * 1024;
const MAX_USER_FILE_NAME_CHARS: usize = 255;
const MAX_USER_FILES_PER_USER: i64 = 200;

#[Object]
impl FileMutation {
    /// Sube (crea o reemplaza) un archivo adjunto cifrado del usuario autenticado.
    #[graphql(name = "uploadUserFile")]
    async fn upload_user_file(
        &self,
        ctx: &Context<'_>,
        input: UploadFileInput,
    ) -> async_graphql::Result<UserFileType> {
        let user = require_auth(ctx)?;
        let parsed_uuid = Uuid::parse_str(input.file_uuid.trim()).map_err(|_| {
            async_graphql::Error::new("El identificador del archivo debe ser un UUID válido")
        })?;
        let file_uuid = parsed_uuid.to_string();
        if input.file_name.chars().count() > MAX_USER_FILE_NAME_CHARS {
            return Err(async_graphql::Error::new(
                "El nombre del archivo excede el máximo permitido (255 caracteres)",
            ));
        }
        if input.file_size < 0 || input.file_size > MAX_USER_FILE_CIPHERTEXT_BYTES as i64 {
            return Err(async_graphql::Error::new("Tamaño de archivo inválido"));
        }
        if input.ciphertext.trim().is_empty() {
            return Err(async_graphql::Error::new("El archivo no puede estar vacío"));
        }
        if input.ciphertext.len() > MAX_USER_FILE_CIPHERTEXT_BYTES {
            return Err(async_graphql::Error::new(
                "El archivo excede el tamaño máximo permitido (10 MB)",
            ));
        }
        let repo = ctx.data::<Arc<dyn UserFileRepository>>()?;
        let existing = repo
            .find(user.user_id, &file_uuid)
            .await
            .map_err(to_gql_error)?;
        let is_new_or_resurrected = existing
            .as_ref()
            .map(|f| f.deleted_at.is_some())
            .unwrap_or(true);
        if is_new_or_resurrected {
            let active_count = repo
                .count_active_for_user(user.user_id)
                .await
                .map_err(to_gql_error)?;
            if active_count >= MAX_USER_FILES_PER_USER {
                return Err(async_graphql::Error::new(
                    "Alcanzaste el límite máximo de archivos guardados",
                ));
            }
        }
        let encrypted_size = input.ciphertext.len() as i64;
        repo.upsert(
            user.user_id,
            &file_uuid,
            &input.ciphertext,
            &input.file_name,
            input.file_size,
            encrypted_size,
        )
        .await
        .map(Into::into)
        .map_err(to_gql_error)
    }

    /// Marca un archivo adjunto del usuario como borrado (tombstone).
    #[graphql(name = "deleteUserFile")]
    async fn delete_user_file(
        &self,
        ctx: &Context<'_>,
        file_uuid: String,
    ) -> async_graphql::Result<bool> {
        let user = require_auth(ctx)?;
        let file_uuid = Uuid::parse_str(file_uuid.trim())
            .map(|u| u.to_string())
            .map_err(|_| {
                async_graphql::Error::new("El identificador del archivo debe ser un UUID válido")
            })?;
        let repo = ctx.data::<Arc<dyn UserFileRepository>>()?;
        repo.soft_delete(user.user_id, &file_uuid)
            .await
            .map_err(to_gql_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::auth::middleware::AuthUser;
    use crate::domain::errors::DomainError;
    use crate::domain::models::user_file::UserFile;
    use async_graphql::{EmptySubscription, Object, Request, Schema};
    use async_trait::async_trait;

    struct DummyQuery;
    #[Object]
    impl DummyQuery {
        async fn ok(&self) -> bool {
            true
        }
    }

    struct StubFileRepo;
    #[async_trait]
    impl UserFileRepository for StubFileRepo {
        async fn upsert(
            &self,
            user_id: Uuid,
            file_uuid: &str,
            ciphertext: &str,
            file_name: &str,
            file_size: i64,
            encrypted_size: i64,
        ) -> Result<UserFile, DomainError> {
            Ok(UserFile {
                user_id,
                file_uuid: file_uuid.to_string(),
                ciphertext: ciphertext.to_string(),
                file_name: file_name.to_string(),
                file_size,
                encrypted_size,
                updated_at: chrono::Utc::now(),
                deleted_at: None,
            })
        }
        async fn count_active_for_user(&self, _user_id: Uuid) -> Result<i64, DomainError> {
            Ok(0)
        }
        async fn soft_delete(&self, _user_id: Uuid, _file_uuid: &str) -> Result<bool, DomainError> {
            Ok(true)
        }
        async fn list_for_user(&self, _user_id: Uuid) -> Result<Vec<UserFile>, DomainError> {
            Ok(vec![])
        }
        async fn find(
            &self,
            _user_id: Uuid,
            _file_uuid: &str,
        ) -> Result<Option<UserFile>, DomainError> {
            Ok(None)
        }
    }

    #[tokio::test]
    async fn upload_user_file_validates_uuid_and_computes_encrypted_size() {
        let repo: Arc<dyn UserFileRepository> = Arc::new(StubFileRepo);
        let schema = Schema::build(DummyQuery, FileMutation::default(), EmptySubscription)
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

        let bad_uuid = Request::new(
            r#"mutation { uploadUserFile(input: { fileUuid: "not-a-uuid", ciphertext: "AAAA", fileName: "a.pdf", fileSize: 3 }) { fileSize encryptedSize } }"#,
        )
        .data(user.clone());
        let res = schema.execute(bad_uuid).await;
        assert!(res.errors.iter().any(|e| e.message.contains("UUID válido")));

        let valid_uuid = Uuid::new_v4();
        let ok_req = Request::new(format!(
            r#"mutation {{ uploadUserFile(input: {{ fileUuid: "{valid_uuid}", ciphertext: "YWJjZGVm", fileName: "a.pdf", fileSize: 3 }}) {{ fileSize encryptedSize }} }}"#
        ))
        .data(user);
        let res = schema.execute(ok_req).await;
        assert!(res.errors.is_empty(), "unexpected errors: {:?}", res.errors);
        let json = res.data.into_json().unwrap();
        assert_eq!(json["uploadUserFile"]["fileSize"], 3);
        assert_eq!(json["uploadUserFile"]["encryptedSize"], 8);
    }

    struct FullQuotaTombstoneRepo {
        tombstone: UserFile,
    }
    #[async_trait]
    impl UserFileRepository for FullQuotaTombstoneRepo {
        async fn upsert(
            &self,
            user_id: Uuid,
            file_uuid: &str,
            ciphertext: &str,
            file_name: &str,
            file_size: i64,
            encrypted_size: i64,
        ) -> Result<UserFile, DomainError> {
            Ok(UserFile {
                user_id,
                file_uuid: file_uuid.to_string(),
                ciphertext: ciphertext.to_string(),
                file_name: file_name.to_string(),
                file_size,
                encrypted_size,
                updated_at: chrono::Utc::now(),
                deleted_at: None,
            })
        }
        async fn count_active_for_user(&self, _user_id: Uuid) -> Result<i64, DomainError> {
            Ok(MAX_USER_FILES_PER_USER)
        }
        async fn soft_delete(&self, _user_id: Uuid, _file_uuid: &str) -> Result<bool, DomainError> {
            Ok(true)
        }
        async fn list_for_user(&self, _user_id: Uuid) -> Result<Vec<UserFile>, DomainError> {
            Ok(vec![])
        }
        async fn find(
            &self,
            _user_id: Uuid,
            file_uuid: &str,
        ) -> Result<Option<UserFile>, DomainError> {
            Ok((self.tombstone.file_uuid == file_uuid).then(|| self.tombstone.clone()))
        }
    }

    #[tokio::test]
    async fn upload_user_file_enforces_quota_on_tombstone_and_canonicalizes_uuid() {
        let user_id = Uuid::new_v4();
        let file_uuid = Uuid::new_v4();
        let repo: Arc<dyn UserFileRepository> = Arc::new(FullQuotaTombstoneRepo {
            tombstone: UserFile {
                user_id,
                file_uuid: file_uuid.to_string(),
                ciphertext: "AAAA".into(),
                file_name: "old.pdf".into(),
                file_size: 3,
                encrypted_size: 4,
                updated_at: chrono::Utc::now(),
                deleted_at: Some(chrono::Utc::now()),
            },
        });
        let schema = Schema::build(DummyQuery, FileMutation::default(), EmptySubscription)
            .data(repo)
            .finish();
        let user = AuthUser {
            user_id,
            email: "u@example.com".into(),
            role: "STUDENT".into(),
            scope: None,
            issued_at: 1,
            token_version: 1,
        };

        // Envía el mismo UUID sin guiones y en mayúsculas: debe canonizarse,
        // detectar el tombstone existente y bloquear la reactivación por cuota llena.
        let simple_upper = file_uuid.simple().to_string().to_uppercase();
        let req = Request::new(format!(
            r#"mutation {{ uploadUserFile(input: {{ fileUuid: "{simple_upper}", ciphertext: "BBBB", fileName: "new.pdf", fileSize: 3 }}) {{ fileUuid }} }}"#
        ))
        .data(user);
        let res = schema.execute(req).await;
        assert!(res
            .errors
            .iter()
            .any(|e| e.message.contains("límite máximo de archivos")));
    }
}
