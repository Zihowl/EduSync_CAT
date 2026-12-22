use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::domain::{
    errors::DomainError,
    models::pending_registration::PendingRegistration,
    ports::pending_registration_repository::PendingRegistrationRepository,
    validation::{constant_time_eq, normalize_email},
};

const PENDING_COLUMNS: &str =
    "id, email, full_name, username, password_hash, verification_token, verification_code, expires_at, attempts, is_dummy, created_at";

#[derive(Clone)]
pub struct PgPendingRegistrationRepository {
    pool: PgPool,
}

impl PgPendingRegistrationRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[derive(FromRow)]
struct PendingRow {
    id: Uuid,
    email: String,
    full_name: String,
    username: String,
    password_hash: String,
    verification_token: Uuid,
    verification_code: String,
    expires_at: DateTime<Utc>,
    attempts: i32,
    is_dummy: bool,
    created_at: DateTime<Utc>,
}

impl From<PendingRow> for PendingRegistration {
    fn from(v: PendingRow) -> Self {
        Self {
            id: v.id,
            email: v.email,
            full_name: v.full_name,
            username: v.username,
            password_hash: v.password_hash,
            verification_token: v.verification_token,
            verification_code: v.verification_code,
            expires_at: v.expires_at,
            attempts: v.attempts,
            is_dummy: v.is_dummy,
            created_at: v.created_at,
        }
    }
}

fn map_sqlx(e: sqlx::Error) -> DomainError {
    DomainError::Internal(format!("Error de base de datos en registros pendientes: {e}"))
}

#[async_trait]
impl PendingRegistrationRepository for PgPendingRegistrationRepository {
    async fn upsert(
        &self,
        email: &str,
        full_name: &str,
        username: &str,
        password_hash: &str,
        verification_token: Uuid,
        verification_code: &str,
        expires_at: DateTime<Utc>,
    ) -> Result<PendingRegistration, DomainError> {
        let (row, _) = self
            .upsert_with_cooldown(
                email,
                full_name,
                username,
                password_hash,
                verification_token,
                verification_code,
                expires_at,
                false,
                0,
            )
            .await?;
        Ok(row)
    }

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
    ) -> Result<(PendingRegistration, bool), DomainError> {
        let email = normalize_email(email);

        let rotated = sqlx::query_as::<_, PendingRow>(&format!(
            "INSERT INTO pending_registrations (email, full_name, username, password_hash, verification_token, verification_code, expires_at, attempts, is_dummy, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, 0, $8, NOW())
             ON CONFLICT (lower(email)) DO UPDATE SET
                 full_name = EXCLUDED.full_name,
                 username = EXCLUDED.username,
                 password_hash = EXCLUDED.password_hash,
                 verification_token = EXCLUDED.verification_token,
                 verification_code = EXCLUDED.verification_code,
                 expires_at = EXCLUDED.expires_at,
                 attempts = 0,
                 is_dummy = EXCLUDED.is_dummy,
                 created_at = NOW()
             WHERE pending_registrations.created_at <= NOW() - make_interval(secs => $9::double precision)
                OR pending_registrations.expires_at <= NOW()
             RETURNING {PENDING_COLUMNS}"
        ))
        .bind(&email)
        .bind(full_name)
        .bind(username)
        .bind(password_hash)
        .bind(verification_token)
        .bind(verification_code)
        .bind(expires_at)
        .bind(is_dummy)
        .bind(cooldown_secs as f64)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx)?;

        if let Some(row) = rotated {
            return Ok((row.into(), true));
        }

        // Cooldown activo: devolver la fila existente sin rotar ni enviar correo.
        let existing = self
            .find_latest_by_email(&email)
            .await?
            .ok_or_else(|| {
                DomainError::Internal("No se encontró el registro pendiente en cooldown".into())
            })?;
        Ok((existing, false))
    }

    async fn find_by_token(
        &self,
        token: Uuid,
    ) -> Result<Option<PendingRegistration>, DomainError> {
        let row = sqlx::query_as::<_, PendingRow>(&format!(
            "SELECT {PENDING_COLUMNS} FROM pending_registrations WHERE verification_token = $1"
        ))
        .bind(token)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx)?;
        Ok(row.map(Into::into))
    }

    async fn find_latest_by_email(
        &self,
        email: &str,
    ) -> Result<Option<PendingRegistration>, DomainError> {
        let email = normalize_email(email);
        let row = sqlx::query_as::<_, PendingRow>(&format!(
            "SELECT {PENDING_COLUMNS}
             FROM pending_registrations
             WHERE lower(email) = $1
             ORDER BY created_at DESC
             LIMIT 1"
        ))
        .bind(email)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx)?;
        Ok(row.map(Into::into))
    }

    async fn verify_code_atomically(
        &self,
        token: Uuid,
        code: &str,
    ) -> Result<Option<PendingRegistration>, DomainError> {
        let mut tx = self.pool.begin().await.map_err(map_sqlx)?;

        let row = sqlx::query_as::<_, PendingRow>(&format!(
            "SELECT {PENDING_COLUMNS}
             FROM pending_registrations
             WHERE verification_token = $1
             FOR UPDATE"
        ))
        .bind(token)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_sqlx)?;

        let Some(entry) = row else {
            tx.rollback().await.ok();
            return Ok(None);
        };

        if entry.expires_at <= Utc::now() {
            sqlx::query("DELETE FROM pending_registrations WHERE id = $1")
                .bind(entry.id)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx)?;
            tx.commit().await.map_err(map_sqlx)?;
            return Ok(None);
        }

        // No borrar la fila al llegar a 5 intentos (ni real ni dummy): mantenerla
        // bloqueada hasta expiración/cooldown cierra tanto el oráculo de enumeración
        // como el bypass del cooldown por 5 fallos.
        if entry.attempts >= 5 {
            tx.rollback().await.ok();
            return Ok(None);
        }

        let matches = !entry.is_dummy
            && constant_time_eq(entry.verification_code.as_bytes(), code.trim().as_bytes());
        if !matches {
            sqlx::query("UPDATE pending_registrations SET attempts = attempts + 1 WHERE id = $1")
                .bind(entry.id)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx)?;
            tx.commit().await.map_err(map_sqlx)?;
            return Ok(None);
        }

        // No borrar aún: el servicio elimina la fila solo si create_user_with_role tiene éxito.
        tx.commit().await.map_err(map_sqlx)?;
        Ok(Some(entry.into()))
    }

    async fn verify_and_create_user_atomically(
        &self,
        token: Uuid,
        code: &str,
        username: &str,
        password_hash: &str,
    ) -> Result<crate::domain::models::user::User, DomainError> {
        use crate::domain::models::user::{User, UserRole};

        let mut tx = self.pool.begin().await.map_err(map_sqlx)?;

        let row = sqlx::query_as::<_, PendingRow>(&format!(
            "SELECT {PENDING_COLUMNS}
             FROM pending_registrations
             WHERE verification_token = $1
             FOR UPDATE"
        ))
        .bind(token)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_sqlx)?;

        let Some(entry) = row else {
            tx.rollback().await.ok();
            return Err(DomainError::BadRequest(
                "Código incorrecto o expirado".to_string(),
            ));
        };

        if entry.expires_at <= Utc::now() {
            sqlx::query("DELETE FROM pending_registrations WHERE id = $1")
                .bind(entry.id)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx)?;
            tx.commit().await.map_err(map_sqlx)?;
            return Err(DomainError::BadRequest(
                "Código incorrecto o expirado".to_string(),
            ));
        }

        if entry.attempts >= 5 {
            tx.rollback().await.ok();
            return Err(DomainError::BadRequest(
                "Código incorrecto o expirado".to_string(),
            ));
        }

        let matches = !entry.is_dummy
            && constant_time_eq(entry.verification_code.as_bytes(), code.trim().as_bytes());
        if !matches {
            sqlx::query("UPDATE pending_registrations SET attempts = attempts + 1 WHERE id = $1")
                .bind(entry.id)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx)?;
            tx.commit().await.map_err(map_sqlx)?;
            return Err(DomainError::BadRequest(
                "Código incorrecto o expirado".to_string(),
            ));
        }

        // Comprobar colisión de correo o nombre de usuario dentro de la misma transacción.
        let email = normalize_email(&entry.email);
        let email_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE lower(email) = $1)")
                .bind(&email)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_sqlx)?;
        if email_exists {
            tx.rollback().await.ok();
            return Err(DomainError::BadRequest(
                "Código incorrecto o expirado".to_string(),
            ));
        }

        let username_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE lower(username) = $1)")
                .bind(username)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_sqlx)?;
        if username_exists {
            tx.rollback().await.ok();
            return Err(DomainError::Conflict(
                "El nombre de usuario ya está en uso".to_string(),
            ));
        }

        // Resolver rol y nombre institucional desde el catálogo de docentes dentro de la transacción.
        let teacher_name: Option<String> =
            sqlx::query_scalar("SELECT name FROM teachers WHERE lower(email) = $1 LIMIT 1")
                .bind(&email)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_sqlx)?;
        let (role_str, full_name) = match teacher_name {
            Some(name) => (UserRole::Teacher.as_str(), Some(name)),
            None => (UserRole::Student.as_str(), None),
        };

        #[derive(FromRow)]
        struct CreatedUserRow {
            id: Uuid,
            email: String,
            username: String,
            full_name: Option<String>,
            password_hash: String,
            role: String,
            is_active: bool,
            is_temp_password: bool,
            failed_login_attempts: i32,
            lockout_until: Option<DateTime<Utc>>,
            tokens_invalid_before: Option<DateTime<Utc>>,
            token_version: i32,
            created_at: DateTime<Utc>,
            updated_at: DateTime<Utc>,
        }

        let created = sqlx::query_as::<_, CreatedUserRow>(
            "INSERT INTO users (email, username, full_name, password_hash, role, is_active, is_temp_password, failed_login_attempts, lockout_until)
             VALUES ($1, $2, $3, $4, $5::user_role, TRUE, FALSE, 0, NULL)
             RETURNING id, email, username, full_name, password_hash, role::text AS role, is_active, is_temp_password, failed_login_attempts, lockout_until, tokens_invalid_before, token_version, created_at, updated_at",
        )
        .bind(&email)
        .bind(username)
        .bind(full_name)
        .bind(password_hash)
        .bind(role_str)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx)?;

        sqlx::query("DELETE FROM pending_registrations WHERE id = $1")
            .bind(entry.id)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx)?;

        tx.commit().await.map_err(map_sqlx)?;

        let role = UserRole::from_str(&created.role)
            .map_err(|e| DomainError::Internal(format!("Error de integridad de rol: {e}")))?;

        Ok(User {
            id: created.id,
            email: created.email.to_ascii_lowercase(),
            username: created.username,
            full_name: created.full_name.unwrap_or_default(),
            password_hash: created.password_hash,
            role,
            is_active: created.is_active,
            is_temp_password: created.is_temp_password,
            failed_login_attempts: created.failed_login_attempts,
            lockout_until: created.lockout_until,
            tokens_invalid_before: created.tokens_invalid_before,
            token_version: created.token_version,
            created_at: created.created_at,
            updated_at: created.updated_at,
        })
    }

    async fn increment_attempts(&self, id: Uuid) -> Result<i32, DomainError> {
        let row: (i32,) = sqlx::query_as(
            "UPDATE pending_registrations SET attempts = attempts + 1 WHERE id = $1 RETURNING attempts",
        )
        .bind(id)
        .fetch_one(&self.pool)
        .await
        .map_err(map_sqlx)?;
        Ok(row.0)
    }

    async fn delete(&self, id: Uuid) -> Result<(), DomainError> {
        sqlx::query("DELETE FROM pending_registrations WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx)?;
        Ok(())
    }
}
