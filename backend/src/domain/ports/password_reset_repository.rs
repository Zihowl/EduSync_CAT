use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::domain::{errors::DomainError, models::password_reset::PasswordReset};

#[async_trait]
pub trait PasswordResetRepository: Send + Sync {
    async fn upsert(
        &self,
        email: &str,
        verification_token: Uuid,
        verification_code: &str,
        expires_at: DateTime<Utc>,
    ) -> Result<PasswordReset, DomainError>;

    /// Upsert atómico respetando la ventana de cooldown. Devuelve `(fila, rotado)`:
    /// si `rotado == false`, la fila ya existía dentro del cooldown y no se modificó.
    async fn upsert_with_cooldown(
        &self,
        email: &str,
        verification_token: Uuid,
        verification_code: &str,
        expires_at: DateTime<Utc>,
        is_dummy: bool,
        cooldown_secs: i64,
    ) -> Result<(PasswordReset, bool), DomainError>;

    async fn find_by_token(
        &self,
        token: Uuid,
    ) -> Result<Option<PasswordReset>, DomainError>;

    /// Busca una solicitud de restablecimiento pendiente por correo (la más reciente).
    async fn find_latest_by_email(
        &self,
        email: &str,
    ) -> Result<Option<PasswordReset>, DomainError>;

    /// Verifica el código de forma atómica (`SELECT ... FOR UPDATE`), contabiliza intentos
    /// también en filas dummy y mantiene la fila bloqueada al llegar a 5 hasta expirar
    /// o superar el cooldown.
    /// Devuelve `Ok(Some(entry))` si el código coincide y quedó marcado como verificado.
    async fn verify_code_atomically(
        &self,
        token: Uuid,
        code: &str,
    ) -> Result<Option<PasswordReset>, DomainError>;

    async fn increment_attempts(&self, id: Uuid) -> Result<i32, DomainError>;

    async fn mark_code_verified(&self, id: Uuid) -> Result<(), DomainError>;

    /// Consume atómicamente un token verificado, no dummy y no expirado.
    async fn consume_verified(&self, token: Uuid) -> Result<Option<String>, DomainError>;

    /// En una única transacción: bloquea la fila OTP, valida código OTP, `code_verified`,
    /// expiración, intentos y `!is_dummy`, actualiza `users.password_hash` e incrementa
    /// `token_version`, y elimina la fila de `password_resets`.
    async fn complete_reset_atomically(
        &self,
        token: Uuid,
        code: &str,
        expected_user_id: Uuid,
        new_password_hash: &str,
    ) -> Result<(), DomainError>;

    async fn delete(&self, id: Uuid) -> Result<(), DomainError>;
}
