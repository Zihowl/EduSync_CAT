use std::env;

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub app_env: String,
    pub allow_test_emails: bool,
    pub app_host: String,
    pub app_port: u16,
    pub database_url: String,
    pub jwt_secret: String,
    pub jwt_expires_in_secs: i64,
    pub cors_origin: String,
    pub brevo_api_key: String,
    pub brevo_sender_email: String,
    pub brevo_sender_name: String,
    /// Ruta al Service Account JSON de Firebase (vacío = push deshabilitado).
    pub fcm_service_account_path: String,
    /// Override del project_id de Firebase. Si está vacío se usa el del JSON.
    pub fcm_project_id: String,
    /// Máximo de conexiones concurrentes en el pool de PostgreSQL.
    pub db_max_connections: u32,
    /// Mínimo de conexiones inactivas en el pool de PostgreSQL.
    pub db_min_connections: u32,
    /// Verificar la conexión con un ping antes de prestarla del pool.
    pub db_test_before_acquire: bool,
    /// Habilita GraphQL Playground e introspección en `GET /graphql` (false por defecto).
    pub enable_graphql_playground: bool,
}

impl AppConfig {
    pub fn from_env() -> Result<Self, String> {
        let app_env = env::var("APP_ENV")
            .unwrap_or_else(|_| "production".to_string())
            .trim()
            .to_ascii_lowercase();
        let is_dev = matches!(app_env.as_str(), "dev" | "development" | "test" | "local");
        let allow_test_emails = env::var("ALLOW_TEST_EMAILS")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);

        let app_port = env::var("APP_PORT")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(3000);
        let jwt_expires_in_secs = env::var("JWT_EXPIRES_IN_SECS")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(86_400);

        let database_url = env::var("DATABASE_URL")
            .map(|v| v.trim().to_string())
            .unwrap_or_default();
        if database_url.is_empty() {
            return Err("DATABASE_URL es obligatorio y no puede estar vacío".to_string());
        }

        let jwt_secret = env::var("JWT_SECRET")
            .map(|v| v.trim().to_string())
            .unwrap_or_default();
        if jwt_secret.is_empty()
            || jwt_secret.eq_ignore_ascii_case("SUPER_SECRET_KEY_DEV_ONLY")
            || jwt_secret.eq_ignore_ascii_case("change_me")
            || (!is_dev && jwt_secret.len() < 32)
        {
            return Err(
                "JWT_SECRET inválido, inseguro o ausente (mínimo 32 caracteres aleatorios en producción)"
                    .to_string(),
            );
        }

        let db_max_connections = env::var("DB_MAX_CONNECTIONS")
            .or_else(|_| env::var("DATABASE_MAX_CONNECTIONS"))
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(50);
        let db_min_connections = env::var("DB_MIN_CONNECTIONS")
            .or_else(|_| env::var("DATABASE_MIN_CONNECTIONS"))
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(5);
        let db_test_before_acquire = env::var("DB_TEST_BEFORE_ACQUIRE")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);
        let enable_graphql_playground = env::var("ENABLE_GRAPHQL_PLAYGROUND")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);

        let cors_origin = env::var("CORS_ORIGIN")
            .unwrap_or_else(|_| "http://localhost:8100".to_string())
            .trim()
            .to_string();
        if !is_dev {
            if cors_origin.is_empty() || cors_origin == "*" {
                return Err(
                    "CORS_ORIGIN no puede estar vacío ni ser '*' en producción".to_string(),
                );
            }
            if cors_origin
                .split(',')
                .map(str::trim)
                .any(|o| o.contains("localhost") || o.contains("127.0.0.1"))
            {
                return Err(
                    "CORS_ORIGIN no debe incluir localhost/127.0.0.1 en producción".to_string(),
                );
            }
        }

        Ok(Self {
            app_env,
            allow_test_emails,
            app_host: env::var("APP_HOST").unwrap_or_else(|_| "127.0.0.1".to_string()),
            app_port,
            database_url,
            jwt_secret,
            jwt_expires_in_secs,
            cors_origin,
            brevo_api_key: env::var("BREVO_API_KEY").unwrap_or_default(),
            brevo_sender_email: env::var("BREVO_SENDER_EMAIL").unwrap_or_default(),
            brevo_sender_name: Self::read_brevo_sender_name(),
            fcm_service_account_path: env::var("FCM_SERVICE_ACCOUNT_PATH").unwrap_or_default(),
            fcm_project_id: env::var("FCM_PROJECT_ID").unwrap_or_default(),
            db_max_connections,
            db_min_connections,
            db_test_before_acquire,
            enable_graphql_playground,
        })
    }

    pub fn is_production(&self) -> bool {
        !matches!(
            self.app_env.as_str(),
            "dev" | "development" | "test" | "local"
        )
    }

    fn read_brevo_sender_name() -> String {
        match env::var("BREVO_SENDER_NAME") {
            Ok(value) => {
                let trimmed = value.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("edusync") {
                    "Zihowl Email Services".to_string()
                } else {
                    trimmed.to_string()
                }
            }
            Err(_) => "Zihowl Email Services".to_string(),
        }
    }
}
