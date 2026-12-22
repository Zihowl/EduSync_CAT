use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::domain::{errors::DomainError, models::pending_registration::PendingRegistration};

#[async_trait]
pub trait PendingRegistrationRepository: Send + Sync {
    async fn upsert(
        &self,
        email: &str,
        full_name: &str,
        username: &str,
        password_hash: &str,
        verification_token: Uuid,
        verification_code: &str,
        expires_at: DateTime<Utc>,
    ) -> Result<PendingRegistration, DomainError>;

    /// Upsert atómico respetando la ventana de cooldown. Devuelve `(fila, rotado)`:
    /// si `rotado == false`, la fila ya existía dentro del cooldown y no se modificó.
    async fn upsert_with_cooldown(
        &self,
        email: &str,
        full_name: &str,
        username: &str,
        password_hash: &str,
        verification_token: Uuid,
        verification_code: &str,
        expires_at: DateTime<Utc>,
        is_dummy: bool,
        cooldown_secs: i64,
    ) -> Result<(PendingRegistration, bool), DomainError>;

    async fn find_by_token(
        &self,
        token: Uuid,
    ) -> Result<Option<PendingRegistration>, DomainError>;

    /// Busca un registro pendiente por correo (el más reciente).
    async fn find_latest_by_email(
        &self,
        email: &str,
    ) -> Result<Option<PendingRegistration>, DomainError>;

    /// Verifica el código de forma atómica (`SELECT ... FOR UPDATE`) sin borrar la fila
    /// cuando coincide, para no perder el OTP si falla la creación posterior del usuario.
    /// Rechaza siempre filas dummy. Si el código no coincide, incrementa intentos y
    /// mantiene la fila bloqueada al llegar a 5 hasta expirar o superar el cooldown.
    async fn verify_code_atomically(
        &self,
        token: Uuid,
        code: &str,
    ) -> Result<Option<PendingRegistration>, DomainError>;

    /// En una única transacción: bloquea la fila OTP, valida código/expiración/intentos/is_dummy,
    /// crea el usuario con las credenciales proporcionadas en este paso (nunca las pre-sembradas)
    /// y elimina el registro pendiente.
    async fn verify_and_create_user_atomically(
        &self,
        token: Uuid,
        code: &str,
        username: &str,
        password_hash: &str,
    ) -> Result<crate::domain::models::user::User, DomainError>;

    async fn increment_attempts(&self, id: Uuid) -> Result<i32, DomainError>;

    async fn delete(&self, id: Uuid) -> Result<(), DomainError>;
}
