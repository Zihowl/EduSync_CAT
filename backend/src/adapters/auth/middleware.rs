use async_graphql::{Context, Error as GqlError};
use axum::http::header::AUTHORIZATION;
use std::sync::Arc;
use uuid::Uuid;

use crate::{
    adapters::auth::jwt::decode_jwt,
    config::AppConfig,
    domain::{models::user::User, ports::user_repository::UserRepository},
};

#[derive(Clone, Debug)]
pub struct AuthUser {
    pub user_id: Uuid,
    #[allow(dead_code)]
    pub email: String,
    pub role: String,
    /// Alcance acotado del token. `None` = sesión completa.
    pub scope: Option<String>,
    /// Momento de emisión del token (epoch seconds).
    pub issued_at: i64,
    /// Versión de sesión del usuario al emitir el token (`users.token_version`).
    pub token_version: i32,
}

/// Alcance del token de un solo propósito para cambiar credenciales.
const CREDENTIAL_CHANGE_SCOPE: &str = "credential_change";

impl AuthUser {
    pub fn is_admin_horarios(&self) -> bool {
        self.role == "ADMIN_HORARIOS" || self.role == "SUPER_ADMIN"
    }

    pub fn is_super_admin(&self) -> bool {
        self.role == "SUPER_ADMIN"
    }

    /// `true` si el token solo autoriza la mutation `ChangeCredentials`.
    pub fn is_credential_change_only(&self) -> bool {
        self.scope.as_deref() == Some(CREDENTIAL_CHANGE_SCOPE)
    }
}

pub fn read_auth_user_from_headers(
    headers: &axum::http::HeaderMap,
    config: &AppConfig,
) -> Option<AuthUser> {
    let header = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let token = header.strip_prefix("Bearer ")?;
    let claims = decode_jwt(token, &config.jwt_secret).ok()?;
    let user_id = Uuid::parse_str(&claims.sub).ok()?;

    Some(AuthUser {
        user_id,
        email: claims.email,
        role: claims.role,
        scope: claims.scope,
        issued_at: claims.iat,
        token_version: claims.tv,
    })
}

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

#[derive(Clone, Debug)]
pub struct CachedAuthValidation {
    pub auth_user: AuthUser,
    pub expires_at: Instant,
}

/// Caché en memoria de corta duración (TTL) para evitar saturar PostgreSQL
/// con verificaciones de sesión repetitivas en cada petición HTTP.
/// - La clave incluye `(user_id, scope)` para impedir que un token acotado
///   (`credential_change`) reutilice una entrada cacheada de sesión completa.
/// - Un contador de generación (`generation`) evita la carrera en la que una
///   petición valida contra la BD antes de una invalidación e inserta después.
#[derive(Default)]
pub struct AuthUserCache {
    entries: RwLock<HashMap<(Uuid, Option<String>), CachedAuthValidation>>,
    generation: AtomicU64,
}

impl AuthUserCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub async fn get(
        &self,
        user_id: &Uuid,
        scope: &Option<String>,
        token_issued_at: i64,
        token_version: i32,
    ) -> Option<AuthUser> {
        let read = self.entries.read().await;
        if let Some(cached) = read.get(&(*user_id, scope.clone())) {
            if Instant::now() < cached.expires_at
                && cached.auth_user.issued_at == token_issued_at
                && cached.auth_user.token_version == token_version
            {
                return Some(cached.auth_user.clone());
            }
        }
        None
    }

    pub async fn insert_if_current(
        &self,
        expected_generation: u64,
        user_id: Uuid,
        auth_user: AuthUser,
        ttl: Duration,
    ) {
        let mut write = self.entries.write().await;
        if self.generation.load(Ordering::Acquire) != expected_generation {
            return;
        }
        if write.len() > 10_000 {
            let now = Instant::now();
            write.retain(|_, v| v.expires_at > now);
        }
        let key = (user_id, auth_user.scope.clone());
        write.insert(
            key,
            CachedAuthValidation {
                auth_user,
                expires_at: Instant::now() + ttl,
            },
        );
    }

    pub async fn insert(&self, user_id: Uuid, auth_user: AuthUser, ttl: Duration) {
        let generation = self.current_generation();
        self.insert_if_current(generation, user_id, auth_user, ttl)
            .await;
    }

    /// Elimina todas las entradas cacheadas de un usuario (sin importar el alcance)
    /// e incrementa la generación para abortar inserciones en vuelo previas.
    pub async fn invalidate(&self, user_id: &Uuid) {
        let mut write = self.entries.write().await;
        self.generation.fetch_add(1, Ordering::Release);
        write.retain(|(id, _), _| id != user_id);
    }
}

pub async fn read_active_auth_user_from_headers(
    headers: &axum::http::HeaderMap,
    config: &AppConfig,
    user_repo: Arc<dyn UserRepository>,
    auth_cache: Option<&Arc<AuthUserCache>>,
) -> Option<AuthUser> {
    let auth_user = read_auth_user_from_headers(headers, config)?;

    // 1. Fast-Path: Retorna de inmediato si la sesión ya fue validada recientemente
    if let Some(cache) = auth_cache {
        if let Some(cached_user) = cache
            .get(
                &auth_user.user_id,
                &auth_user.scope,
                auth_user.issued_at,
                auth_user.token_version,
            )
            .await
        {
            return Some(cached_user);
        }
    }

    let generation_before_db = auth_cache.map(|c| c.current_generation());

    // 2. Slow-Path: Única consulta a Postgres que trae datos, rol, estado activo y token_version
    match user_repo.find_by_id(auth_user.user_id).await {
        Ok(Some(User {
            id,
            email,
            role,
            is_active: true,
            token_version,
            ..
        })) => {
            // Revocación exacta independiente de la granularidad del reloj:
            // el claim `tv` debe coincidir con `users.token_version`.
            if auth_user.token_version != token_version {
                return None;
            }

            let validated = AuthUser {
                user_id: id,
                email,
                role: role.as_str().to_string(),
                scope: auth_user.scope,
                issued_at: auth_user.issued_at,
                token_version,
            };

            // Guarda en caché por 30 segundos solo si no ocurrió una invalidación en vuelo
            if let (Some(cache), Some(generation)) = (auth_cache, generation_before_db) {
                cache
                    .insert_if_current(generation, id, validated.clone(), Duration::from_secs(30))
                    .await;
            }

            Some(validated)
        }
        _ => None,
    }
}

pub fn require_admin(ctx: &Context<'_>) -> Result<AuthUser, GqlError> {
    let user = ctx
        .data_opt::<AuthUser>()
        .cloned()
        .ok_or_else(|| GqlError::new("No autorizado"))?;
    if user.is_credential_change_only() || !user.is_admin_horarios() {
        return Err(GqlError::new("Acceso denegado"));
    }
    Ok(user)
}

pub fn require_auth(ctx: &Context<'_>) -> Result<AuthUser, GqlError> {
    let user = ctx
        .data_opt::<AuthUser>()
        .cloned()
        .ok_or_else(|| GqlError::new("No autorizado"))?;
    if user.is_credential_change_only() {
        return Err(GqlError::new("Acceso denegado"));
    }
    Ok(user)
}

pub fn require_super_admin(ctx: &Context<'_>) -> Result<AuthUser, GqlError> {
    let user = ctx
        .data_opt::<AuthUser>()
        .cloned()
        .ok_or_else(|| GqlError::new("No autorizado"))?;
    if user.is_credential_change_only() || !user.is_super_admin() {
        return Err(GqlError::new("Acceso denegado"));
    }
    Ok(user)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::auth::jwt::{encode_jwt, JwtClaims};
    use crate::domain::errors::DomainError;
    use crate::domain::models::user::UserRole;
    use async_trait::async_trait;
    use axum::http::HeaderMap;
    use chrono::Utc;
    use tokio::sync::Mutex;

    struct FakeUserRepo {
        user: Mutex<User>,
    }

    #[async_trait]
    impl UserRepository for FakeUserRepo {
        async fn find_all(&self) -> Result<Vec<User>, DomainError> {
            Ok(vec![self.user.lock().await.clone()])
        }
        async fn find_by_id(&self, id: Uuid) -> Result<Option<User>, DomainError> {
            let u = self.user.lock().await.clone();
            Ok((u.id == id).then_some(u))
        }
        async fn find_by_email(&self, _email: &str) -> Result<Option<User>, DomainError> {
            Ok(None)
        }
        async fn find_by_username(&self, _username: &str) -> Result<Option<User>, DomainError> {
            Ok(None)
        }
        async fn create_admin(
            &self,
            _email: &str,
            _username: &str,
            _full_name: &str,
            _password_hash: &str,
            _is_super_admin: bool,
        ) -> Result<User, DomainError> {
            Err(DomainError::Internal("unused".into()))
        }
        async fn create_user_with_role(
            &self,
            _email: &str,
            _username: &str,
            _full_name: &str,
            _password_hash: &str,
            _role: &str,
        ) -> Result<User, DomainError> {
            Err(DomainError::Internal("unused".into()))
        }
        async fn increment_failed_login_attempts(&self, _user_id: Uuid) -> Result<(), DomainError> {
            Ok(())
        }
        async fn reset_failed_login_attempts(&self, _user_id: Uuid) -> Result<(), DomainError> {
            Ok(())
        }
        async fn set_lockout_until(
            &self,
            _user_id: Uuid,
            _until: Option<chrono::DateTime<Utc>>,
        ) -> Result<(), DomainError> {
            Ok(())
        }
        async fn set_is_active(&self, _user_id: Uuid, _is_active: bool) -> Result<User, DomainError> {
            Err(DomainError::Internal("unused".into()))
        }
        async fn update_credentials(
            &self,
            _user_id: Uuid,
            _email: &str,
            _password_hash: &str,
            _is_temp_password: bool,
        ) -> Result<User, DomainError> {
            Err(DomainError::Internal("unused".into()))
        }
    }

    fn test_config() -> AppConfig {
        AppConfig {
            app_host: "127.0.0.1".into(),
            app_port: 3000,
            database_url: String::new(),
            jwt_secret: "test-secret-key-for-unit-tests".into(),
            jwt_expires_in_secs: 3600,
            cors_origin: "*".into(),
            brevo_api_key: String::new(),
            brevo_sender_email: String::new(),
            brevo_sender_name: String::new(),
            genesis_super_admin_email: String::new(),
            genesis_super_admin_password: String::new(),
            genesis_super_admin_name: String::new(),
            fcm_service_account_path: String::new(),
            fcm_project_id: String::new(),
            db_max_connections: 1,
            db_min_connections: 1,
            db_test_before_acquire: false,
            enable_graphql_playground: false,
        }
    }

    fn bearer_headers(token: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(
            AUTHORIZATION,
            format!("Bearer {token}").parse().expect("header válido"),
        );
        h
    }

    #[tokio::test]
    async fn cache_isolates_full_session_and_credential_change_scopes() {
        let cache = AuthUserCache::new();
        let user_id = Uuid::new_v4();
        let full = AuthUser {
            user_id,
            email: "admin@example.com".into(),
            role: "SUPER_ADMIN".into(),
            scope: None,
            issued_at: 100,
            token_version: 1,
        };
        cache.insert(user_id, full, Duration::from_secs(30)).await;

        assert!(cache.get(&user_id, &None, 100, 1).await.is_some());
        assert!(cache
            .get(&user_id, &Some(CREDENTIAL_CHANGE_SCOPE.to_string()), 100, 1)
            .await
            .is_none());
    }

    #[tokio::test]
    async fn cache_invalidate_prevents_in_flight_insert_race() {
        let cache = AuthUserCache::new();
        let user_id = Uuid::new_v4();
        let gen_before_db = cache.current_generation();

        cache.invalidate(&user_id).await;

        let stale = AuthUser {
            user_id,
            email: "admin@example.com".into(),
            role: "SUPER_ADMIN".into(),
            scope: None,
            issued_at: 100,
            token_version: 1,
        };
        cache
            .insert_if_current(gen_before_db, user_id, stale, Duration::from_secs(30))
            .await;

        assert!(cache.get(&user_id, &None, 100, 1).await.is_none());
    }

    #[tokio::test]
    async fn token_version_revokes_old_and_accepts_new_token_in_same_second() {
        let config = test_config();
        let user_id = Uuid::new_v4();
        let now_ts = Utc::now().timestamp();
        let user = User {
            id: user_id,
            email: "user@example.com".into(),
            username: "user".into(),
            full_name: "User".into(),
            password_hash: "hash".into(),
            role: UserRole::Student,
            is_active: true,
            is_temp_password: false,
            failed_login_attempts: 0,
            lockout_until: None,
            tokens_invalid_before: Some(Utc::now()),
            token_version: 2,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let repo: Arc<dyn UserRepository> = Arc::new(FakeUserRepo {
            user: Mutex::new(user),
        });
        let cache = Arc::new(AuthUserCache::new());

        let old_token = encode_jwt(
            &JwtClaims {
                sub: user_id.to_string(),
                email: "user@example.com".into(),
                role: "STUDENT".into(),
                exp: now_ts + 3600,
                iat: now_ts,
                scope: None,
                tv: 1,
            },
            &config.jwt_secret,
        )
        .unwrap();
        let new_token = encode_jwt(
            &JwtClaims {
                sub: user_id.to_string(),
                email: "user@example.com".into(),
                role: "STUDENT".into(),
                exp: now_ts + 3600,
                iat: now_ts,
                scope: None,
                tv: 2,
            },
            &config.jwt_secret,
        )
        .unwrap();

        assert!(read_active_auth_user_from_headers(
            &bearer_headers(&old_token),
            &config,
            repo.clone(),
            Some(&cache)
        )
        .await
        .is_none());
        assert!(read_active_auth_user_from_headers(
            &bearer_headers(&new_token),
            &config,
            repo,
            Some(&cache)
        )
        .await
        .is_some());
    }

    #[tokio::test]
    async fn legacy_jwt_without_tv_is_rejected() {
        use jsonwebtoken::{encode, EncodingKey, Header};
        #[derive(serde::Serialize)]
        struct LegacyClaims {
            sub: String,
            email: String,
            role: String,
            exp: i64,
            iat: i64,
        }

        let config = test_config();
        let user_id = Uuid::new_v4();
        let now_ts = Utc::now().timestamp();
        let user = User {
            id: user_id,
            email: "user@example.com".into(),
            username: "user".into(),
            full_name: "User".into(),
            password_hash: "hash".into(),
            role: UserRole::Student,
            is_active: true,
            is_temp_password: false,
            failed_login_attempts: 0,
            lockout_until: None,
            tokens_invalid_before: Some(Utc::now()),
            token_version: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let repo: Arc<dyn UserRepository> = Arc::new(FakeUserRepo {
            user: Mutex::new(user),
        });
        let cache = Arc::new(AuthUserCache::new());

        let legacy_token = encode(
            &Header::default(),
            &LegacyClaims {
                sub: user_id.to_string(),
                email: "user@example.com".into(),
                role: "STUDENT".into(),
                exp: now_ts + 3600,
                iat: now_ts,
            },
            &EncodingKey::from_secret(config.jwt_secret.as_bytes()),
        )
        .unwrap();

        assert!(read_active_auth_user_from_headers(
            &bearer_headers(&legacy_token),
            &config,
            repo,
            Some(&cache)
        )
        .await
        .is_none());
    }
}
