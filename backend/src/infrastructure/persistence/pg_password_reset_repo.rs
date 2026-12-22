use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::domain::{
    errors::DomainError,
    models::password_reset::PasswordReset,
    ports::password_reset_repository::PasswordResetRepository,
    validation::{constant_time_eq, normalize_email},
};

const RESET_COLUMNS: &str =
    "id, email, verification_token, verification_code, expires_at, attempts, code_verified, is_dummy, created_at";

#[derive(Clone)]
pub struct PgPasswordResetRepository {
    pool: PgPool,
}

impl PgPasswordResetRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[derive(FromRow)]
struct PasswordResetRow {
    id: Uuid,
    email: String,
    verification_token: Uuid,
    verification_code: String,
    expires_at: DateTime<Utc>,
    attempts: i32,
    code_verified: bool,
    is_dummy: bool,
    created_at: DateTime<Utc>,
}

impl From<PasswordResetRow> for PasswordReset {
    fn from(v: PasswordResetRow) -> Self {
        Self {
            id: v.id,
            email: v.email,
            verification_token: v.verification_token,
            verification_code: v.verification_code,
            expires_at: v.expires_at,
            attempts: v.attempts,
            code_verified: v.code_verified,
            is_dummy: v.is_dummy,
            created_at: v.created_at,
        }
    }
}

fn map_sqlx(e: sqlx::Error) -> DomainError {
    DomainError::Internal(format!(
        "Error de base de datos en restablecimientos de contraseña: {e}"
    ))
}

#[async_trait]
impl PasswordResetRepository for PgPasswordResetRepository {
    async fn upsert(
        &self,
        email: &str,
        verification_token: Uuid,
        verification_code: &str,
        expires_at: DateTime<Utc>,
    ) -> Result<PasswordReset, DomainError> {
        let (row, _) = self
            .upsert_with_cooldown(
                email,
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
        verification_token: Uuid,
        verification_code: &str,
        expires_at: DateTime<Utc>,
        is_dummy: bool,
        cooldown_secs: i64,
    ) -> Result<(PasswordReset, bool), DomainError> {
        let email = normalize_email(email);

        let rotated = sqlx::query_as::<_, PasswordResetRow>(&format!(
            "INSERT INTO password_resets (email, verification_token, verification_code, expires_at, attempts, code_verified, is_dummy, created_at)
             VALUES ($1, $2, $3, $4, 0, FALSE, $5, NOW())
             ON CONFLICT (lower(email)) DO UPDATE SET
                 verification_token = EXCLUDED.verification_token,
                 verification_code = EXCLUDED.verification_code,
                 expires_at = EXCLUDED.expires_at,
                 attempts = 0,
                 code_verified = FALSE,
                 is_dummy = EXCLUDED.is_dummy,
                 created_at = NOW()
             WHERE password_resets.created_at <= NOW() - make_interval(secs => $6::double precision)
                OR password_resets.expires_at <= NOW()
             RETURNING {RESET_COLUMNS}"
        ))
        .bind(&email)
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
                DomainError::Internal("No se encontró el restablecimiento en cooldown".into())
            })?;
        Ok((existing, false))
    }

    async fn find_by_token(
        &self,
        token: Uuid,
    ) -> Result<Option<PasswordReset>, DomainError> {
        let row = sqlx::query_as::<_, PasswordResetRow>(&format!(
            "SELECT {RESET_COLUMNS} FROM password_resets WHERE verification_token = $1"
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
    ) -> Result<Option<PasswordReset>, DomainError> {
        let email = normalize_email(email);
        let row = sqlx::query_as::<_, PasswordResetRow>(&format!(
            "SELECT {RESET_COLUMNS}
             FROM password_resets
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
    ) -> Result<Option<PasswordReset>, DomainError> {
        let mut tx = self.pool.begin().await.map_err(map_sqlx)?;

        let row = sqlx::query_as::<_, PasswordResetRow>(&format!(
            "SELECT {RESET_COLUMNS}
             FROM password_resets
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
            sqlx::query("DELETE FROM password_resets WHERE id = $1")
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
            sqlx::query("UPDATE password_resets SET attempts = attempts + 1 WHERE id = $1")
                .bind(entry.id)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx)?;
            tx.commit().await.map_err(map_sqlx)?;
            return Ok(None);
        }

        sqlx::query("UPDATE password_resets SET code_verified = TRUE WHERE id = $1")
            .bind(entry.id)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx)?;
        tx.commit().await.map_err(map_sqlx)?;
        let mut verified: PasswordReset = entry.into();
        verified.code_verified = true;
        Ok(Some(verified))
    }

    async fn increment_attempts(&self, id: Uuid) -> Result<i32, DomainError> {
        let row: (i32,) = sqlx::query_as(
            "UPDATE password_resets SET attempts = attempts + 1 WHERE id = $1 RETURNING attempts",
        )
        .bind(id)
        .fetch_one(&self.pool)
        .await
        .map_err(map_sqlx)?;
        Ok(row.0)
    }

    async fn mark_code_verified(&self, id: Uuid) -> Result<(), DomainError> {
        sqlx::query("UPDATE password_resets SET code_verified = TRUE WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx)?;
        Ok(())
    }

    async fn consume_verified(&self, token: Uuid) -> Result<Option<String>, DomainError> {
        let email: Option<String> = sqlx::query_scalar(
            "DELETE FROM password_resets
             WHERE verification_token = $1
               AND code_verified = TRUE
               AND is_dummy = FALSE
               AND expires_at > NOW()
             RETURNING email",
        )
        .bind(token)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx)?;
        Ok(email)
    }

    async fn complete_reset_atomically(
        &self,
        token: Uuid,
        code: &str,
        expected_user_id: Uuid,
        new_password_hash: &str,
    ) -> Result<(), DomainError> {
        let mut tx = self.pool.begin().await.map_err(map_sqlx)?;

        let row = sqlx::query_as::<_, PasswordResetRow>(&format!(
            "SELECT {RESET_COLUMNS}
             FROM password_resets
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
            sqlx::query("DELETE FROM password_resets WHERE id = $1")
                .bind(entry.id)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx)?;
            tx.commit().await.map_err(map_sqlx)?;
            return Err(DomainError::BadRequest(
                "Código incorrecto o expirado".to_string(),
            ));
        }

        if entry.attempts >= 5 || !entry.code_verified {
            tx.rollback().await.ok();
            return Err(DomainError::BadRequest(
                "Código incorrecto o expirado".to_string(),
            ));
        }

        let matches = !entry.is_dummy
            && constant_time_eq(entry.verification_code.as_bytes(), code.trim().as_bytes());
        if !matches {
            sqlx::query("UPDATE password_resets SET attempts = attempts + 1 WHERE id = $1")
                .bind(entry.id)
                .execute(&mut *tx)
                .await
                .map_err(map_sqlx)?;
            tx.commit().await.map_err(map_sqlx)?;
            return Err(DomainError::BadRequest(
                "Código incorrecto o expirado".to_string(),
            ));
        }

        let updated = sqlx::query(
            "UPDATE users
             SET password_hash = $1,
                 is_temp_password = FALSE,
                 failed_login_attempts = 0,
                 lockout_until = NULL,
                 tokens_invalid_before = NOW(),
                 token_version = token_version + 1,
                 updated_at = NOW()
             WHERE id = $2",
        )
        .bind(new_password_hash)
        .bind(expected_user_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx)?;

        if updated.rows_affected() != 1 {
            tx.rollback().await.ok();
            return Err(DomainError::NotFound(
                "No existe una cuenta registrada con ese correo".to_string(),
            ));
        }

        sqlx::query("DELETE FROM password_resets WHERE id = $1")
            .bind(entry.id)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx)?;

        tx.commit().await.map_err(map_sqlx)?;
        Ok(())
    }

    async fn delete(&self, id: Uuid) -> Result<(), DomainError> {
        sqlx::query("DELETE FROM password_resets WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx)?;
        Ok(())
    }
}
