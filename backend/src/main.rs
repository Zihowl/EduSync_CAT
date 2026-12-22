use std::{net::SocketAddr, sync::Arc};

use backend::adapters::{
    auth::middleware::{read_active_auth_user_from_headers, AuthUserCache},
    graphql::{
        realtime::RealtimeBroadcaster,
        schema::build_schema,
    },
    rest::{
        public_schedules,
        upload_handler::{preview_schedule_upload, upload_schedule},
    },
};
use argon2::{password_hash::SaltString, Argon2, PasswordHasher};
use async_graphql::http::{playground_source, GraphQLPlaygroundConfig};
use async_graphql_axum::{GraphQLProtocol, GraphQLRequest, GraphQLResponse, GraphQLWebSocket};
use axum::{
    extract::{ws::WebSocketUpgrade, DefaultBodyLimit, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse},
    routing::{get, post},
    Extension, Json, Router,
};
use backend::config::AppConfig;
use backend::domain::{
    ports::{
        allowed_domain_repository::AllowedDomainRepository,
        audit_log_repository::AuditLogRepository, building_repository::BuildingRepository,
        classroom_repository::ClassroomRepository,
        collaboration_repository::CollaborationRepository, group_repository::GroupRepository,
        password_reset_repository::PasswordResetRepository,
        pending_registration_repository::PendingRegistrationRepository,
        schedule_slot_repository::ScheduleSlotRepository,
        school_year_repository::SchoolYearRepository, subject_repository::SubjectRepository,
        teacher_repository::TeacherRepository,
        user_backup_repository::UserBackupRepository,
        user_file_repository::UserFileRepository, user_repository::UserRepository,
    },
    services::{
        auth_service::AuthService, building_service::BuildingService,
        classroom_service::ClassroomService,
        collaboration_service::CollaborationService, config_service::ConfigService,
        excel_service::ExcelService, group_service::GroupService,
        schedule_service::ScheduleService, subject_service::SubjectService,
        teacher_service::TeacherService, user_service::UserService,
    },
};
use backend::domain::ports::notification_sender::NotificationSender;
use backend::infrastructure::email::brevo_sender::BrevoEmailSender;
use backend::infrastructure::fcm::sender::{FcmSender, NoopNotificationSender};
use backend::infrastructure::persistence::{
    pg_allowed_domain_repo::PgAllowedDomainRepository, pg_audit_log_repo::PgAuditLogRepository,
    pg_building_repo::PgBuildingRepository, pg_classroom_repo::PgClassroomRepository,
    pg_collaboration_repo::PgCollaborationRepository, pg_group_repo::PgGroupRepository,
    pg_password_reset_repo::PgPasswordResetRepository,
    pg_pending_registration_repo::PgPendingRegistrationRepository,
    pg_schedule_slot_repo::PgScheduleSlotRepository,
    pg_school_year_repo::PgSchoolYearRepository, pg_subject_repo::PgSubjectRepository,
    pg_teacher_repo::PgTeacherRepository,
    pg_user_backup_repo::PgUserBackupRepository,
    pg_user_file_repo::PgUserFileRepository, pg_user_repo::PgUserRepository,
};
use rand::prelude::{IndexedRandom, SliceRandom};
use rand::RngExt;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::ConnectOptions;
use std::str::FromStr;
use std::time::Duration;
use backend::AppState;
use tower_http::compression::CompressionLayer;
use tower_http::cors::{Any, CorsLayer};
use tower_http::limit::RequestBodyLimitLayer;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let config = Arc::new(match AppConfig::from_env() {
        Ok(cfg) => cfg,
        Err(e) => {
            tracing::error!(error = %e, "Configuración inválida");
            eprintln!("Error de configuración: {e}");
            std::process::exit(1);
        }
    });
    let connect_options = match PgConnectOptions::from_str(&config.database_url) {
        Ok(opts) => opts
            .log_slow_statements(tracing::log::LevelFilter::Warn, Duration::from_secs(5)),
        Err(e) => {
            tracing::error!(error = %e, "DATABASE_URL inválida");
            eprintln!("DATABASE_URL inválida: {}", e);
            std::process::exit(1);
        }
    };
    let pool = match PgPoolOptions::new()
        .min_connections(config.db_min_connections)
        .max_connections(config.db_max_connections)
        .acquire_timeout(Duration::from_secs(10))
        .idle_timeout(Some(Duration::from_secs(600)))
        .max_lifetime(Some(Duration::from_secs(1800)))
        .test_before_acquire(config.db_test_before_acquire)
        .connect_with(connect_options)
        .await
    {
        Ok(p) => p,
        Err(e) => {
            tracing::error!(error = %e, "No se pudo conectar a la base de datos");
            eprintln!("Error al conectar a la base de datos: {}", e);
            std::process::exit(1);
        }
    };

    if let Err(e) = sqlx::migrate!("./migrations").run(&pool).await {
        tracing::error!(error = %e, "Fallo al ejecutar migraciones de la base de datos");
        eprintln!("Error al ejecutar migraciones: {}", e);
        std::process::exit(1);
    }

    let user_repo: Arc<dyn UserRepository> = Arc::new(PgUserRepository::new(pool.clone()));
    let allowed_domain_repo: Arc<dyn AllowedDomainRepository> =
        Arc::new(PgAllowedDomainRepository::new(pool.clone()));
    let audit_log_repo: Arc<dyn AuditLogRepository> =
        Arc::new(PgAuditLogRepository::new(pool.clone()));
    let school_year_repo: Arc<dyn SchoolYearRepository> =
        Arc::new(PgSchoolYearRepository::new(pool.clone()));
    let teacher_repo: Arc<dyn TeacherRepository> = Arc::new(PgTeacherRepository::new(pool.clone()));
    let subject_repo: Arc<dyn SubjectRepository> = Arc::new(PgSubjectRepository::new(pool.clone()));
    let building_repo: Arc<dyn BuildingRepository> =
        Arc::new(PgBuildingRepository::new(pool.clone()));
    let classroom_repo: Arc<dyn ClassroomRepository> =
        Arc::new(PgClassroomRepository::new(pool.clone()));
    let group_repo: Arc<dyn GroupRepository> = Arc::new(PgGroupRepository::new(pool.clone()));
    let schedule_repo: Arc<dyn ScheduleSlotRepository> =
        Arc::new(PgScheduleSlotRepository::new(pool.clone()));
    let pending_registration_repo: Arc<dyn PendingRegistrationRepository> =
        Arc::new(PgPendingRegistrationRepository::new(pool.clone()));
    let password_reset_repo: Arc<dyn PasswordResetRepository> =
        Arc::new(PgPasswordResetRepository::new(pool.clone()));
    let user_backup_repo: Arc<dyn UserBackupRepository> =
        Arc::new(PgUserBackupRepository::new(pool.clone()));
    let user_file_repo: Arc<dyn UserFileRepository> =
        Arc::new(PgUserFileRepository::new(pool.clone()));
    let collaboration_repo: Arc<dyn CollaborationRepository> =
        Arc::new(PgCollaborationRepository::new(pool.clone()));

    genesis_protocol(user_repo.clone(), &config).await?;

    if config.brevo_api_key.trim().is_empty() || config.brevo_sender_email.trim().is_empty() {
        tracing::warn!(
            "Brevo no está configurado por completo. El correo real fallará hasta completar BREVO_API_KEY y BREVO_SENDER_EMAIL."
        );
    }

    let brevo_email_sender = Arc::new(BrevoEmailSender::new(
        config.brevo_api_key.clone(),
        config.brevo_sender_email.clone(),
        config.brevo_sender_name.clone(),
        config.allow_test_emails,
    ));

    let user_service = Arc::new(
        UserService::new(
            user_repo.clone(),
            allowed_domain_repo.clone(),
            brevo_email_sender.clone(),
        )
        .with_print_dev_secrets(!config.is_production() && config.allow_test_emails),
    );
    let auth_service = Arc::new(
        AuthService::new(
            user_repo.clone(),
            config.jwt_secret.clone(),
            config.jwt_expires_in_secs,
        )
        .with_registration_deps(
            allowed_domain_repo.clone(),
            pending_registration_repo.clone(),
            teacher_repo.clone(),
            brevo_email_sender.clone(),
        )
        .with_password_reset_repo(password_reset_repo.clone()),
    );
    let config_service = Arc::new(ConfigService::new(
        allowed_domain_repo.clone(),
        user_repo.clone(),
        school_year_repo.clone(),
    ));
    let auth_cache = Arc::new(AuthUserCache::new());

    let teacher_service = Arc::new(
        TeacherService::new(teacher_repo.clone(), allowed_domain_repo.clone())
            .with_user_repo(user_repo.clone())
            .with_auth_cache(auth_cache.clone()),
    );
    let subject_service = Arc::new(SubjectService::new(subject_repo.clone()));
    let building_service = Arc::new(BuildingService::new(building_repo.clone()));
    let classroom_service = Arc::new(ClassroomService::new(classroom_repo.clone()));
    let group_service = Arc::new(GroupService::new(group_repo.clone()));
    let schedule_service = Arc::new(ScheduleService::new(
        schedule_repo.clone(),
        teacher_repo.clone(),
        subject_repo.clone(),
        classroom_repo.clone(),
        group_repo.clone(),
    ));
    let excel_service = Arc::new(ExcelService::new(
        teacher_service.clone(),
        subject_service.clone(),
        building_service.clone(),
        classroom_service.clone(),
        group_service.clone(),
        schedule_service.clone(),
    ));
    let notification_sender: Arc<dyn NotificationSender> = if config.fcm_service_account_path
        .trim()
        .is_empty()
    {
        tracing::warn!(
            "FCM_SERVICE_ACCOUNT_PATH no configurado: push deshabilitado (notification_events sigue activo)"
        );
        Arc::new(NoopNotificationSender)
    } else {
        let project_id_override = if config.fcm_project_id.trim().is_empty() {
            None
        } else {
            Some(config.fcm_project_id.as_str())
        };
        match FcmSender::from_service_account_file(
            &config.fcm_service_account_path,
            project_id_override,
        ) {
            Ok(sender) => {
                tracing::info!("FCM configurado correctamente");
                Arc::new(sender)
            }
            Err(e) => {
                tracing::warn!(error = %e, "No se pudo iniciar FcmSender; usando Noop");
                Arc::new(NoopNotificationSender)
            }
        }
    };

    let collaboration_service = Arc::new(CollaborationService::new(
        collaboration_repo.clone(),
        user_repo.clone(),
        notification_sender.clone(),
    ));
    let realtime = Arc::new(RealtimeBroadcaster::new());

    spawn_audit_retention_task(audit_log_repo.clone());
    spawn_otp_cleanup_task(pool.clone());

    let mut schema_builder = build_schema()
        .data(auth_service.clone())
        .data(user_service.clone())
        .data(config_service.clone())
        .data(audit_log_repo.clone())
        .data(teacher_service.clone())
        .data(subject_service.clone())
        .data(building_service.clone())
        .data(classroom_service.clone())
        .data(group_service.clone())
        .data(schedule_service.clone())
        .data(user_backup_repo.clone())
        .data(user_file_repo.clone())
        .data(collaboration_service.clone())
        .data(config.clone())
        .data(realtime.clone())
        .data(auth_cache.clone())
        .data(user_repo.clone());
    if !config.enable_graphql_playground {
        schema_builder = schema_builder.disable_introspection();
    }
    let schema = schema_builder.finish();

    let state = AppState {
        config: config.clone(),
        user_repo: user_repo.clone(),
        schema,
        realtime,
        teacher_service: teacher_service.clone(),
        subject_service: subject_service.clone(),
        classroom_service: classroom_service.clone(),
        group_service: group_service.clone(),
        schedule_service,
        excel_service,
        auth_cache,
    };

    let cors = build_cors_layer(&config.cors_origin, config.is_production())?;
    let rate_limiter = Arc::new(RateLimiter::new());

    const GRAPHQL_BODY_LIMIT_BYTES: usize = 12 * 1024 * 1024;
    const UPLOAD_BODY_LIMIT_BYTES: usize = 11 * 1024 * 1024;

    let graphql_routes = Router::new()
        .route("/graphql", post(graphql_handler).get(graphql_playground))
        .layer(RequestBodyLimitLayer::new(GRAPHQL_BODY_LIMIT_BYTES));

    let upload_routes = Router::new()
        .route("/api/academic/upload-schedule", post(upload_schedule))
        .route(
            "/api/academic/upload-schedule/preview",
            post(preview_schedule_upload),
        )
        .layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT_BYTES));

    let app = Router::new()
        .route("/health", get(health_handler))
        .merge(graphql_routes)
        .route("/graphql/ws", get(graphql_ws_handler))
        .merge(upload_routes)
        .route("/api/public/schedules", get(public_schedules))
        .layer(Extension(config.clone()))
        .layer(axum::middleware::from_fn_with_state(
            rate_limiter,
            rate_limit_middleware,
        ))
        .layer(axum::middleware::from_fn_with_state(
            config.clone(),
            security_headers_middleware,
        ))
        .layer(cors)
        .layer(CompressionLayer::new())
        .with_state(state);

    let addr: SocketAddr = format!("{}:{}", config.app_host, config.app_port).parse()?;
    tracing::info!("Backend Rust escuchando en http://{}", addr);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;

    Ok(())
}

async fn security_headers_middleware(
    State(config): State<Arc<AppConfig>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let is_playground_request = req.method() == axum::http::Method::GET
        && req.uri().path() == "/graphql"
        && config.enable_graphql_playground;

    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        axum::http::header::X_FRAME_OPTIONS,
        HeaderValue::from_static("DENY"),
    );
    headers.insert(
        axum::http::header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(
        axum::http::header::STRICT_TRANSPORT_SECURITY,
        HeaderValue::from_static("max-age=31536000; includeSubDomains"),
    );
    let csp = if is_playground_request {
        "default-src 'self' 'unsafe-inline' 'unsafe-eval' https://cdn.jsdelivr.net https://fonts.googleapis.com https://fonts.gstatic.com; img-src 'self' data: https://cdn.jsdelivr.net; frame-ancestors 'none'"
    } else {
        "default-src 'self'; frame-ancestors 'none'"
    };
    headers.insert(
        axum::http::header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(csp),
    );
    headers.insert(
        axum::http::header::HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    response
}

async fn health_handler() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

async fn graphql_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    req: GraphQLRequest,
) -> GraphQLResponse {
    let mut request = req.into_inner();
    if let Some(auth_user) = read_active_auth_user_from_headers(
        &headers,
        &state.config,
        state.user_repo.clone(),
        Some(&state.auth_cache),
    )
    .await
    {
        request = request.data(auth_user);
    }

    state.schema.execute(request).await.into()
}

fn parse_ws_authorization(
    value: &serde_json::Value,
) -> Result<Option<&str>, async_graphql::Error> {
    if value.is_null() {
        // Payload ausente/null: conexión anónima permitida (solo Schedules).
        return Ok(None);
    }
    let Some(map) = value.as_object() else {
        return Err(async_graphql::Error::new("No autorizado"));
    };
    let Some(raw) = map.get("authorization").or_else(|| map.get("Authorization")) else {
        // Clave ausente: conexión anónima permitida (solo Schedules).
        return Ok(None);
    };
    let header = raw
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.starts_with("Bearer "))
        .ok_or_else(|| async_graphql::Error::new("No autorizado"))?;
    Ok(Some(header))
}

async fn graphql_ws_handler(
    State(state): State<AppState>,
    protocol: GraphQLProtocol,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    let schema = state.schema.clone();
    let config = state.config.clone();
    let user_repo = state.user_repo.clone();
    let auth_cache = state.auth_cache.clone();

    ws.protocols(async_graphql::http::ALL_WEBSOCKET_PROTOCOLS)
        .on_upgrade(move |socket| {
            GraphQLWebSocket::new(socket, schema, protocol)
                .on_connection_init(move |value: serde_json::Value| {
                    let config = config.clone();
                    let user_repo = user_repo.clone();
                    let auth_cache = auth_cache.clone();
                    async move {
                        let raw_auth = parse_ws_authorization(&value)?;

                        let mut data = async_graphql::Data::default();
                        data.insert(backend::adapters::graphql::schema::WsOnlyConnection);
                        let Some(auth_header) = raw_auth else {
                            // Conexión anónima (p. ej. kiosko público): solo recibirá Schedules.
                            data.insert(backend::adapters::graphql::realtime::WsViewer {
                                user: None,
                                token_exp: None,
                            });
                            return Ok(data);
                        };

                        let token_str = auth_header
                            .strip_prefix("Bearer ")
                            .ok_or_else(|| async_graphql::Error::new("No autorizado"))?;
                        let claims = backend::adapters::auth::jwt::decode_jwt(
                            token_str,
                            &config.jwt_secret,
                        )
                        .map_err(|_| async_graphql::Error::new("No autorizado"))?;

                        let mut headers = HeaderMap::new();
                        let header_value = HeaderValue::from_str(auth_header)
                            .map_err(|_| async_graphql::Error::new("No autorizado"))?;
                        headers.insert(axum::http::header::AUTHORIZATION, header_value);

                        let auth_user = read_active_auth_user_from_headers(
                            &headers,
                            &config,
                            user_repo,
                            Some(&auth_cache),
                        )
                        .await
                        .ok_or_else(|| async_graphql::Error::new("No autorizado"))?;

                        if auth_user.is_credential_change_only() {
                            return Err(async_graphql::Error::new("Acceso denegado"));
                        }

                        data.insert(backend::adapters::graphql::realtime::WsViewer {
                            user: Some(auth_user.clone()),
                            token_exp: Some(claims.exp),
                        });
                        data.insert(auth_user);
                        Ok(data)
                    }
                })
                .serve()
        })
}

async fn graphql_playground(Extension(config): Extension<Arc<AppConfig>>) -> impl IntoResponse {
    if !config.enable_graphql_playground {
        return StatusCode::NOT_FOUND.into_response();
    }
    Html(playground_source(GraphQLPlaygroundConfig::new("/graphql"))).into_response()
}

// Checa si la base de datos tiene usuarios. Si no tiene, o si solo tiene un usuario
// con email @setup.local, genera credenciales de súper administrador.
// En producción nunca imprime la contraseña en stdout: la guarda en un archivo 0600.
async fn genesis_protocol(
    user_repo: Arc<dyn UserRepository>,
    config: &AppConfig,
) -> anyhow::Result<()> {
    let users = user_repo.find_all().await.map_err(anyhow::Error::msg)?;

    let mut replace_existing_user_id: Option<uuid::Uuid> = None;

    if users.is_empty() {
        tracing::warn!("Base de datos vacía. Iniciando Protocolo Génesis...");
    } else if users.len() == 1 && users[0].email.ends_with("@setup.local") {
        tracing::warn!("Unico usuario setup.local detectado. Regenerando credenciales...");
        replace_existing_user_id = Some(users[0].id);
    } else {
        tracing::info!("Protocolo Génesis ya ejecutado: No se necesita regenerar.");
        return Ok(());
    }

    // Random generator instance
    let mut rng = rand::rng();

    // Generate credentials once and hash password
    let email = generate_genesis_email(&mut rng);
    let password = generate_genesis_password(&mut rng);
    let hash = hash_password(&password)?;

    // En producción escribir primero el archivo con modo 0600 antes de crear el
    // usuario en BD, para evitar un admin sin contraseña conocida si falla disco/permisos.
    let creds_path = "genesis_credentials.tmp";
    let write_creds_file = !(!config.is_production() && config.allow_test_emails);
    if write_creds_file {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            const O_NOFOLLOW: i32 = 0o400000;
            opts.mode(0o600).custom_flags(O_NOFOLLOW);
        }
        let mut file = opts.open(creds_path)?;
        if !file.metadata()?.is_file() {
            return Err(anyhow::Error::msg(
                "genesis_credentials.tmp debe ser un archivo regular",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        writeln!(file, "email={email}\npassword={password}")?;
        file.sync_all()?;
    }

    let db_result = if let Some(user_id) = replace_existing_user_id {
        user_repo
            .update_credentials(user_id, &email, &hash, true)
            .await
            .map(|_| ())
            .map_err(anyhow::Error::msg)
    } else {
        user_repo
            .create_admin(
                &email,
                &backend::domain::validation::username_from_email(&email),
                "Súper Administrador",
                &hash,
                true,
            )
            .await
            .map(|_| ())
            .map_err(anyhow::Error::msg)
    };

    if let Err(err) = db_result {
        if write_creds_file {
            let _ = std::fs::remove_file(creds_path);
        }
        return Err(err);
    }

    if write_creds_file {
        tracing::warn!(
            path = creds_path,
            "Protocolo Génesis completado: credenciales escritas en archivo local con permisos 0600 (elimínalo tras primer acceso)."
        );
    } else {
        println!("=============================================");
        println!(" CREDENCIALES DE SÚPER ADMINISTRADOR (DEV)");
        println!("=============================================");
        println!(" Correo:     {}", email);
        println!(" Contraseña: {}", password);
        println!("=============================================");
    }

    Ok(())
}

fn generate_genesis_email(rng: &mut impl rand::Rng) -> String {
    let random_hex: String = (0..8)
        .map(|_| format!("{:x}", rng.random_range(0..16)))
        .collect();
    format!("admin-{}@setup.local", random_hex)
}

fn generate_genesis_password(rng: &mut impl rand::Rng) -> String {
    let uppercase = "ABCDEFGHIJKLMNOPQRSTUVWXYZ".chars().collect::<Vec<_>>();
    let lowercase = "abcdefghijklmnopqrstuvwxyz".chars().collect::<Vec<_>>();
    let numbers = "0123456789".chars().collect::<Vec<_>>();
    let symbols = "!@#$%^&*()-_=+[]{}<>?".chars().collect::<Vec<_>>();

    let mut password_chars = vec![
        *uppercase.choose(rng).unwrap_or(&'A'),
        *lowercase.choose(rng).unwrap_or(&'a'),
        *numbers.choose(rng).unwrap_or(&'0'),
        *symbols.choose(rng).unwrap_or(&'!'),
    ];

    let mut all_chars: Vec<char> = uppercase;
    all_chars.extend(lowercase);
    all_chars.extend(numbers);
    all_chars.extend(symbols);

    for _ in 4..32 {
        password_chars.push(*all_chars.choose(rng).unwrap());
    }

    password_chars.shuffle(rng);
    password_chars.iter().collect()
}

fn hash_password(password: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut argon2::password_hash::rand_core::OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| {
            anyhow::Error::msg(format!(
                "Error al generar el hash de la contraseña de Génesis: {e}"
            ))
        })
}

struct RateLimiter {
    buckets: tokio::sync::Mutex<std::collections::HashMap<String, std::collections::VecDeque<std::time::Instant>>>,
}

impl RateLimiter {
    fn new() -> Self {
        Self {
            buckets: tokio::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    async fn check(&self, key: String, max_requests: usize, window: Duration) -> bool {
        let now = std::time::Instant::now();
        let mut buckets = self.buckets.lock().await;
        if buckets.len() > 10_000 {
            buckets.retain(|_, q| q.back().map(|t| now.duration_since(*t) < window).unwrap_or(false));
        }
        let queue = buckets.entry(key).or_default();
        while let Some(front) = queue.front() {
            if now.duration_since(*front) >= window {
                queue.pop_front();
            } else {
                break;
            }
        }
        if queue.len() >= max_requests {
            return false;
        }
        queue.push_back(now);
        true
    }
}

fn client_ip_from_request(req: &axum::extract::Request) -> String {
    let peer_ip = req
        .extensions()
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());

    // Solo confiar en cabeceras de proxy (Cloudflare/tunnel) cuando el socket
    // proviene de loopback, para evitar spoofing desde la LAN.
    let trust_proxy_headers = peer_ip.map(|ip| ip.is_loopback()).unwrap_or(false);
    if trust_proxy_headers {
        if let Some(cf_ip) = req
            .headers()
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return cf_ip.to_string();
        }
        if let Some(fwd) = req
            .headers()
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return fwd.to_string();
        }
    }

    peer_ip
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn is_sensitive_auth_operation(body: &[u8]) -> bool {
    const SENSITIVE_OPS: &[&str] = &[
        "Login",
        "Register",
        "RequestPasswordReset",
        "VerifyPasswordResetCode",
        "VerifyEmail",
        "CompletePasswordReset",
    ];
    if body.is_empty() {
        return false;
    }
    // Parsear el JSON decodifica escapes Unicode (\u004cogin -> Login) y evita
    // el bypass por padding/comentarios > 65 KB.
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(body) else {
        // Fail-closed ante cuerpos malformados enviados a POST /graphql.
        return true;
    };
    let check_obj = |obj: &serde_json::Map<String, serde_json::Value>| -> bool {
        if let Some(op_name) = obj.get("operationName").and_then(|v| v.as_str()) {
            if SENSITIVE_OPS.iter().any(|op| op_name.contains(op)) {
                return true;
            }
        }
        if let Some(query) = obj.get("query").and_then(|v| v.as_str()) {
            if SENSITIVE_OPS.iter().any(|op| query.contains(op)) {
                return true;
            }
        }
        false
    };
    match &json {
        serde_json::Value::Object(obj) => check_obj(obj),
        serde_json::Value::Array(items) => items
            .iter()
            .any(|item| item.as_object().map(check_obj).unwrap_or(true)),
        _ => true,
    }
}

async fn rate_limit_middleware(
    State(limiter): State<Arc<RateLimiter>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let path = req.uri().path().to_string();
    if path == "/health" {
        return next.run(req).await;
    }

    let ip = client_ip_from_request(&req);
    // Límites dimensionados para redes escolares detrás de NAT compartida.
    let global_ok = limiter
        .check(format!("global:{ip}"), 600, Duration::from_secs(60))
        .await;
    if !global_ok {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({ "error": "Demasiadas solicitudes. Intenta más tarde." })),
        )
            .into_response();
    }

    if path == "/graphql" && req.method() == axum::http::Method::POST {
        let (parts, body) = req.into_parts();
        let bytes = match axum::body::to_bytes(body, 12 * 1024 * 1024).await {
            Ok(b) => b,
            Err(_) => {
                return (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    Json(serde_json::json!({ "error": "Cuerpo de solicitud demasiado grande" })),
                )
                    .into_response();
            }
        };

        if is_sensitive_auth_operation(&bytes) {
            let auth_ok = limiter
                .check(format!("auth:{ip}"), 40, Duration::from_secs(60))
                .await;
            if !auth_ok {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({
                        "errors": [{ "message": "Demasiados intentos. Espera un minuto antes de reintentar." }]
                    })),
                )
                    .into_response();
            }
        }

        let req = axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes));
        return next.run(req).await;
    }

    next.run(req).await
}

fn build_cors_layer(cors_origin: &str, is_production: bool) -> anyhow::Result<CorsLayer> {
    use axum::http::{header, Method};

    let mut layer = CorsLayer::new()
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::ACCEPT,
            axum::http::HeaderName::from_static("x-requested-with"),
        ])
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS]);

    if cors_origin.trim() == "*" {
        if is_production {
            return Err(anyhow::Error::msg(
                "CORS_ORIGIN='*' está prohibido en producción.",
            ));
        }
        return Ok(layer.allow_origin(Any));
    }

    let origins: Vec<HeaderValue> = cors_origin
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|origin| origin.parse::<HeaderValue>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| anyhow::Error::msg(format!("Valor de CORS_ORIGIN inválido: {e}")))?;

    if origins.is_empty() {
        return Err(anyhow::Error::msg(
            "CORS_ORIGIN está vacío. Usa uno o más orígenes separados por comas.",
        ));
    }

    layer = layer.allow_origin(origins);
    Ok(layer)
}

fn spawn_otp_cleanup_task(pool: sqlx::PgPool) {
    tokio::spawn(async move {
        const CLEANUP_INTERVAL_SECS: u64 = 60 * 10;
        let mut interval = tokio::time::interval(Duration::from_secs(CLEANUP_INTERVAL_SECS));
        loop {
            interval.tick().await;
            let resets = sqlx::query("DELETE FROM password_resets WHERE expires_at <= NOW()")
                .execute(&pool)
                .await;
            let pending =
                sqlx::query("DELETE FROM pending_registrations WHERE expires_at <= NOW()")
                    .execute(&pool)
                    .await;
            match (resets, pending) {
                (Ok(r), Ok(p)) => {
                    let removed = r.rows_affected() + p.rows_affected();
                    if removed > 0 {
                        tracing::info!(
                            resets_removed = r.rows_affected(),
                            pending_removed = p.rows_affected(),
                            "OTP: limpieza periódica de filas expiradas completada"
                        );
                    }
                }
                (r, p) => {
                    if let Err(err) = r {
                        tracing::warn!(error = %err, "OTP: fallo al purgar password_resets expirados");
                    }
                    if let Err(err) = p {
                        tracing::warn!(error = %err, "OTP: fallo al purgar pending_registrations expirados");
                    }
                }
            }
        }
    });
}

fn spawn_audit_retention_task(audit_repo: Arc<dyn AuditLogRepository>) {
    tokio::spawn(async move {
        const RETENTION_MONTHS: i32 = 12;
        const RETENTION_INTERVAL_SECS: u64 = 60 * 60 * 24;

        if let Err(err) = audit_repo.delete_older_than_months(RETENTION_MONTHS).await {
            tracing::warn!(error = %err, months = RETENTION_MONTHS, "AUDITORÍA: limpieza inicial de retención fallida");
        }

        let mut interval =
            tokio::time::interval(std::time::Duration::from_secs(RETENTION_INTERVAL_SECS));

        loop {
            interval.tick().await;

            match audit_repo.delete_older_than_months(RETENTION_MONTHS).await {
                Ok(removed) => {
                    tracing::info!(
                        removed,
                        months = RETENTION_MONTHS,
                        "AUDITORÍA: limpieza de retención completada"
                    );
                }
                Err(err) => {
                    tracing::warn!(error = %err, months = RETENTION_MONTHS, "AUDITORÍA: limpieza de retención fallida");
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_config(enable_graphql_playground: bool) -> Arc<AppConfig> {
        Arc::new(AppConfig {
            app_env: "test".into(),
            allow_test_emails: false,
            app_host: "127.0.0.1".into(),
            app_port: 3000,
            database_url: String::new(),
            jwt_secret: "test".into(),
            jwt_expires_in_secs: 3600,
            cors_origin: "*".into(),
            brevo_api_key: String::new(),
            brevo_sender_email: String::new(),
            brevo_sender_name: String::new(),
            fcm_service_account_path: String::new(),
            fcm_project_id: String::new(),
            db_max_connections: 1,
            db_min_connections: 1,
            db_test_before_acquire: false,
            enable_graphql_playground,
        })
    }

    async fn spawn_test_router(config: Arc<AppConfig>) -> String {
        let app = Router::new()
            .route(
                "/graphql",
                get(graphql_playground).post(|| async { StatusCode::OK }),
            )
            .layer(Extension(config.clone()))
            .layer(axum::middleware::from_fn_with_state(
                config,
                security_headers_middleware,
            ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn playground_csp_applies_only_when_enabled_on_get_graphql() {
        let client = reqwest::Client::new();

        // Flag encendido: GET /graphql usa CSP relajada, POST /graphql usa CSP estricta
        let base_on = spawn_test_router(make_config(true)).await;
        let get_res = client.get(format!("{base_on}/graphql")).send().await.unwrap();
        assert_eq!(get_res.status(), reqwest::StatusCode::OK);
        let get_csp = get_res
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(get_csp.contains("cdn.jsdelivr.net"));

        let post_res = client
            .post(format!("{base_on}/graphql"))
            .send()
            .await
            .unwrap();
        let post_csp = post_res
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap();
        assert_eq!(post_csp, "default-src 'self'; frame-ancestors 'none'");

        // Flag apagado: GET /graphql devuelve 404 con CSP estricta
        let base_off = spawn_test_router(make_config(false)).await;
        let off_res = client
            .get(format!("{base_off}/graphql"))
            .send()
            .await
            .unwrap();
        assert_eq!(off_res.status(), reqwest::StatusCode::NOT_FOUND);
        let off_csp = off_res
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap();
        assert_eq!(off_csp, "default-src 'self'; frame-ancestors 'none'");
    }

    #[test]
    fn parse_ws_authorization_rejects_malformed_and_allows_absent() {
        assert_eq!(parse_ws_authorization(&serde_json::json!(null)).unwrap(), None);
        assert_eq!(parse_ws_authorization(&serde_json::json!({})).unwrap(), None);
        assert_eq!(
            parse_ws_authorization(&serde_json::json!({ "authorization": "Bearer abc" })).unwrap(),
            Some("Bearer abc")
        );
        assert!(parse_ws_authorization(&serde_json::json!("abc")).is_err());
        assert!(parse_ws_authorization(&serde_json::json!(42)).is_err());
        assert!(parse_ws_authorization(&serde_json::json!([])).is_err());
        assert!(parse_ws_authorization(&serde_json::json!({ "authorization": null })).is_err());
        assert!(parse_ws_authorization(&serde_json::json!({ "authorization": "" })).is_err());
        assert!(parse_ws_authorization(&serde_json::json!({ "authorization": 123 })).is_err());
        assert!(
            parse_ws_authorization(&serde_json::json!({ "Authorization": "Basic xyz" })).is_err()
        );
    }

    #[test]
    fn sensitive_auth_detection_handles_unicode_escapes_and_large_payloads() {
        // Escape Unicode \u004cogin -> Login
        let escaped = br#"{"query":"mutation { \u004cogin { accessToken } }"}"#;
        assert!(is_sensitive_auth_operation(escaped));

        // Payload > 65 KB con padding no debe hacer fail-open
        let padding = " ".repeat(70_000);
        let padded = format!(r#"{{"query":"mutation {{ Login {{ accessToken }} }}","pad":"{padding}"}}"#);
        assert!(is_sensitive_auth_operation(padded.as_bytes()));

        // Operación no sensible
        let normal = br#"{"query":"{ GetSchedules { id } }"}"#;
        assert!(!is_sensitive_auth_operation(normal));

        // JSON inválido -> fail-closed
        assert!(is_sensitive_auth_operation(b"{not json"));

        // Array con elemento no-objeto -> fail-closed
        assert!(is_sensitive_auth_operation(br#"[{"query":"{ GetSchedules { id } }"}, 123]"#));
    }

    #[test]
    fn client_ip_trusts_proxy_headers_only_from_loopback() {
        let make_req = |peer: &str, cf: &str| {
            let mut req = axum::extract::Request::builder()
                .uri("/graphql")
                .header("cf-connecting-ip", cf)
                .body(axum::body::Body::empty())
                .unwrap();
            let addr: SocketAddr = peer.parse().unwrap();
            req.extensions_mut().insert(axum::extract::ConnectInfo(addr));
            req
        };

        assert_eq!(
            client_ip_from_request(&make_req("127.0.0.1:54321", "203.0.113.9")),
            "203.0.113.9"
        );
        assert_eq!(
            client_ip_from_request(&make_req("192.168.1.50:54321", "203.0.113.9")),
            "192.168.1.50"
        );
    }

    #[tokio::test]
    async fn rate_limiter_enforces_window_limit() {
        let limiter = RateLimiter::new();
        assert!(limiter.check("k".into(), 2, Duration::from_secs(60)).await);
        assert!(limiter.check("k".into(), 2, Duration::from_secs(60)).await);
        assert!(!limiter.check("k".into(), 2, Duration::from_secs(60)).await);
        assert!(limiter.check("other".into(), 2, Duration::from_secs(60)).await);
    }

    #[test]
    fn cors_rejects_wildcard_in_production() {
        assert!(build_cors_layer("*", true).is_err());
        assert!(build_cors_layer("https://cat.zihowl.dev", true).is_ok());
        assert!(build_cors_layer("*", false).is_ok());
    }

    #[tokio::test]
    async fn ws_extension_blocks_queries_and_mutations() {
        use async_graphql::{EmptySubscription, Object, Request, Schema};
        use backend::adapters::graphql::schema::{WsOnlyConnection, WsSubscriptionOnlyExtension};

        struct DummyQuery;
        #[Object]
        impl DummyQuery {
            async fn ping(&self) -> &str {
                "pong"
            }
        }

        struct DummyMutation;
        #[Object]
        impl DummyMutation {
            async fn do_thing(&self) -> bool {
                true
            }
        }

        let schema = Schema::build(DummyQuery, DummyMutation, EmptySubscription)
            .extension(WsSubscriptionOnlyExtension)
            .finish();

        // HTTP (sin WsOnlyConnection) sí permite query
        let http_res = schema.execute(Request::new("{ ping }")).await;
        assert!(http_res.errors.is_empty());

        // WS (con WsOnlyConnection) rechaza query y mutation
        let ws_query = schema
            .execute(Request::new("{ ping }").data(WsOnlyConnection))
            .await;
        assert!(ws_query
            .errors
            .iter()
            .any(|e| e.message.contains("Solo se permiten subscripciones por WebSocket")));

        let ws_mutation = schema
            .execute(Request::new("mutation { doThing }").data(WsOnlyConnection))
            .await;
        assert!(ws_mutation
            .errors
            .iter()
            .any(|e| e.message.contains("Solo se permiten subscripciones por WebSocket")));
    }
}
