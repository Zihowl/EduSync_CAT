use std::{
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

use async_graphql::{Context, Enum, SimpleObject, Subscription};
use chrono::Utc;
use futures_util::stream::{self, Stream};
use tokio::sync::broadcast;

use crate::adapters::auth::middleware::{AuthUser, AuthUserCache};
use crate::domain::models::user::User;
use crate::domain::ports::user_repository::UserRepository;

/// Contexto del cliente conectado a `/graphql/ws`.
/// `user: None` representa una conexión anónima (por ejemplo, el kiosko público),
/// restringida exclusivamente a `RealtimeScope::Schedules`.
#[derive(Clone, Debug)]
pub struct WsViewer {
    pub user: Option<AuthUser>,
    pub token_exp: Option<i64>,
}

#[derive(Enum, Copy, Clone, Debug, Eq, PartialEq)]
pub enum RealtimeScope {
    AllowedDomains,
    CurrentSchoolYear,
    AuditLogs,
    Users,
    Teachers,
    Subjects,
    Buildings,
    Classrooms,
    Groups,
    Schedules,
    /// Cambios en la colaboración de tareas (compartir, responder, recordar).
    Collaboration,
}

#[derive(SimpleObject, Clone)]
pub struct RealtimeEvent {
    pub scopes: Vec<RealtimeScope>,
}

/// Filtra los scopes de un evento según el rol del usuario suscrito.
pub fn filter_scopes_for_user(scopes: &[RealtimeScope], user: &AuthUser) -> Vec<RealtimeScope> {
    scopes
        .iter()
        .copied()
        .filter(|scope| match scope {
            RealtimeScope::AuditLogs => user.is_super_admin(),
            RealtimeScope::AllowedDomains
            | RealtimeScope::CurrentSchoolYear
            | RealtimeScope::Users => user.is_admin_horarios(),
            RealtimeScope::Teachers
            | RealtimeScope::Subjects
            | RealtimeScope::Buildings
            | RealtimeScope::Classrooms
            | RealtimeScope::Groups
            | RealtimeScope::Schedules
            | RealtimeScope::Collaboration => true,
        })
        .collect()
}

/// Filtra los scopes para un viewer WS (anónimo solo recibe `Schedules`).
pub fn filter_scopes_for_viewer(
    scopes: &[RealtimeScope],
    user: Option<&AuthUser>,
) -> Vec<RealtimeScope> {
    match user {
        Some(u) => filter_scopes_for_user(scopes, u),
        None => scopes
            .iter()
            .copied()
            .filter(|s| matches!(s, RealtimeScope::Schedules))
            .collect(),
    }
}

#[derive(Clone)]
pub struct RealtimeBroadcaster {
    sender: broadcast::Sender<RealtimeEvent>,
}

impl RealtimeBroadcaster {
    pub fn new() -> Self {
        // Buffer incrementado a 1024 para evitar descartes por Lagged en miles de sockets concurrentes
        let (sender, _) = broadcast::channel(1024);
        Self { sender }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<RealtimeEvent> {
        self.sender.subscribe()
    }

    pub fn publish_scopes(&self, scopes: &[RealtimeScope]) {
        let _ = self.sender.send(RealtimeEvent {
            scopes: scopes.to_vec(),
        });
    }
}

pub fn publish_realtime_event(ctx: &Context<'_>, scopes: &[RealtimeScope]) {
    if let Some(broadcaster) = ctx.data_opt::<Arc<RealtimeBroadcaster>>() {
        broadcaster.publish_scopes(scopes);
    }
}

#[derive(Default)]
pub struct RealtimeSubscription;

#[Subscription]
impl RealtimeSubscription {
    #[graphql(name = "RealtimeEvents")]
    async fn realtime_events(
        &self,
        ctx: &Context<'_>,
    ) -> async_graphql::Result<Pin<Box<dyn Stream<Item = RealtimeEvent> + Send>>> {
        let mut viewer = ctx
            .data_opt::<WsViewer>()
            .cloned()
            .unwrap_or_else(|| WsViewer {
                user: ctx.data_opt::<AuthUser>().cloned(),
                token_exp: None,
            });
        if viewer
            .user
            .as_ref()
            .is_some_and(AuthUser::is_credential_change_only)
        {
            return Err(async_graphql::Error::new("Acceso denegado"));
        }

        let user_repo = ctx.data_opt::<Arc<dyn UserRepository>>().cloned();
        let auth_cache = ctx.data_opt::<Arc<AuthUserCache>>().cloned();

        // Validación eager en cada subscribe: impide esquivar la revalidación de 30 s
        // rotando suscripciones dentro de la misma conexión WebSocket.
        if !revalidate_viewer(&mut viewer, user_repo.as_ref(), auth_cache.as_ref()).await {
            return Err(async_graphql::Error::new("No autorizado"));
        }

        let broadcaster = ctx.data_unchecked::<Arc<RealtimeBroadcaster>>().clone();
        let receiver = broadcaster.subscribe();
        let recheck_interval = Duration::from_secs(30);

        struct StreamState {
            receiver: broadcast::Receiver<RealtimeEvent>,
            viewer: WsViewer,
            user_repo: Option<Arc<dyn UserRepository>>,
            auth_cache: Option<Arc<AuthUserCache>>,
            last_checked: Instant,
        }

        let initial = StreamState {
            receiver,
            viewer,
            user_repo,
            auth_cache,
            last_checked: Instant::now(),
        };

        Ok(Box::pin(stream::unfold(initial, move |mut st| async move {
            loop {
                match st.receiver.recv().await {
                    Ok(event) => {
                        if let Some(exp) = st.viewer.token_exp {
                            if Utc::now().timestamp() >= exp {
                                return None;
                            }
                        }

                        if st.viewer.user.is_some()
                            && st.last_checked.elapsed() >= recheck_interval
                        {
                            if !revalidate_viewer(
                                &mut st.viewer,
                                st.user_repo.as_ref(),
                                st.auth_cache.as_ref(),
                            )
                            .await
                            {
                                return None;
                            }
                            st.last_checked = Instant::now();
                        }

                        let filtered =
                            filter_scopes_for_viewer(&event.scopes, st.viewer.user.as_ref());
                        if filtered.is_empty() {
                            continue;
                        }
                        return Some((RealtimeEvent { scopes: filtered }, st));
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        })))
    }
}

async fn revalidate_viewer(
    viewer: &mut WsViewer,
    user_repo: Option<&Arc<dyn UserRepository>>,
    auth_cache: Option<&Arc<AuthUserCache>>,
) -> bool {
    if let Some(exp) = viewer.token_exp {
        if Utc::now().timestamp() >= exp {
            return false;
        }
    }

    let Some(current_user) = viewer.user.clone() else {
        return true;
    };
    let Some(repo) = user_repo else {
        // Fail-closed: un viewer autenticado sin repositorio no puede revalidarse.
        return false;
    };

    let fresh = match auth_cache {
        Some(cache) => match cache
            .get(
                &current_user.user_id,
                &current_user.scope,
                current_user.issued_at,
                current_user.token_version,
            )
            .await
        {
            Some(u) => Some(u),
            None => fetch_and_validate_user(repo, Some(cache), &current_user).await,
        },
        None => fetch_and_validate_user(repo, None, &current_user).await,
    };

    match fresh {
        Some(updated) => {
            viewer.user = Some(updated);
            true
        }
        None => false,
    }
}

async fn fetch_and_validate_user(
    repo: &Arc<dyn UserRepository>,
    auth_cache: Option<&Arc<AuthUserCache>>,
    current: &AuthUser,
) -> Option<AuthUser> {
    let generation = auth_cache.map(|c| c.current_generation());
    match repo.find_by_id(current.user_id).await {
        Ok(Some(User {
            id,
            email,
            role,
            is_active: true,
            token_version,
            ..
        })) if token_version == current.token_version => {
            let validated = AuthUser {
                user_id: id,
                email,
                role: role.as_str().to_string(),
                scope: current.scope.clone(),
                issued_at: current.issued_at,
                token_version,
            };
            if let (Some(cache), Some(g)) = (auth_cache, generation) {
                cache
                    .insert_if_current(g, id, validated.clone(), Duration::from_secs(30))
                    .await;
            }
            Some(validated)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn make_user(role: &str) -> AuthUser {
        AuthUser {
            user_id: Uuid::new_v4(),
            email: "u@example.com".into(),
            role: role.into(),
            scope: None,
            issued_at: 1,
            token_version: 1,
        }
    }

    #[test]
    fn filter_scopes_enforces_role_boundaries() {
        let all = vec![
            RealtimeScope::AuditLogs,
            RealtimeScope::Users,
            RealtimeScope::AllowedDomains,
            RealtimeScope::CurrentSchoolYear,
            RealtimeScope::Schedules,
            RealtimeScope::Collaboration,
        ];

        let anonymous = filter_scopes_for_viewer(&all, None);
        assert_eq!(anonymous, vec![RealtimeScope::Schedules]);

        let student = filter_scopes_for_viewer(&all, Some(&make_user("STUDENT")));
        assert_eq!(
            student,
            vec![RealtimeScope::Schedules, RealtimeScope::Collaboration]
        );

        let admin = filter_scopes_for_viewer(&all, Some(&make_user("ADMIN_HORARIOS")));
        assert!(admin.contains(&RealtimeScope::Users));
        assert!(!admin.contains(&RealtimeScope::AuditLogs));

        let super_admin = filter_scopes_for_viewer(&all, Some(&make_user("SUPER_ADMIN")));
        assert_eq!(super_admin.len(), all.len());
    }

    #[tokio::test]
    async fn revalidate_viewer_is_fail_closed_and_handles_expiry_revocation_and_role_update() {
        use crate::domain::errors::DomainError;
        use crate::domain::models::user::UserRole;
        use async_trait::async_trait;

        struct StubUserRepo {
            user: Option<User>,
        }
        #[async_trait]
        impl UserRepository for StubUserRepo {
            async fn find_all(&self) -> Result<Vec<User>, DomainError> { Ok(vec![]) }
            async fn find_by_id(&self, _: Uuid) -> Result<Option<User>, DomainError> { Ok(self.user.clone()) }
            async fn find_by_email(&self, _: &str) -> Result<Option<User>, DomainError> { Ok(None) }
            async fn find_by_username(&self, _: &str) -> Result<Option<User>, DomainError> { Ok(None) }
            async fn create_admin(&self, _: &str, _: &str, _: &str, _: &str, _: bool) -> Result<User, DomainError> { Err(DomainError::Internal("unused".into())) }
            async fn create_user_with_role(&self, _: &str, _: &str, _: &str, _: &str, _: &str) -> Result<User, DomainError> { Err(DomainError::Internal("unused".into())) }
            async fn increment_failed_login_attempts(&self, _: Uuid) -> Result<(), DomainError> { Ok(()) }
            async fn reset_failed_login_attempts(&self, _: Uuid) -> Result<(), DomainError> { Ok(()) }
            async fn set_lockout_until(&self, _: Uuid, _: Option<chrono::DateTime<Utc>>) -> Result<(), DomainError> { Ok(()) }
            async fn set_is_active(&self, _: Uuid, _: bool) -> Result<User, DomainError> { Err(DomainError::Internal("unused".into())) }
            async fn update_credentials(&self, _: Uuid, _: &str, _: &str, _: bool) -> Result<User, DomainError> { Err(DomainError::Internal("unused".into())) }
        }

        let user_id = Uuid::new_v4();
        let future_exp = Utc::now().timestamp() + 3600;
        let past_exp = Utc::now().timestamp() - 1;

        // 1) Sin UserRepository -> fail-closed
        let mut no_repo = WsViewer {
            user: Some(make_user("STUDENT")),
            token_exp: Some(future_exp),
        };
        assert!(!revalidate_viewer(&mut no_repo, None, None).await);

        // 2) Token expirado -> rechazado
        let mut expired = WsViewer {
            user: Some(make_user("STUDENT")),
            token_exp: Some(past_exp),
        };
        let ok_repo: Arc<dyn UserRepository> = Arc::new(StubUserRepo { user: None });
        assert!(!revalidate_viewer(&mut expired, Some(&ok_repo), None).await);

        // 3) token_version revocado -> rechazado
        let revoked_user = User {
            id: user_id,
            email: "u@example.com".into(),
            username: "u".into(),
            full_name: "U".into(),
            password_hash: "h".into(),
            role: UserRole::Student,
            is_active: true,
            is_temp_password: false,
            failed_login_attempts: 0,
            lockout_until: None,
            tokens_invalid_before: None,
            token_version: 2,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let rev_repo: Arc<dyn UserRepository> = Arc::new(StubUserRepo { user: Some(revoked_user.clone()) });
        let mut rev_viewer = WsViewer {
            user: Some(AuthUser {
                user_id,
                email: "u@example.com".into(),
                role: "STUDENT".into(),
                scope: None,
                issued_at: 1,
                token_version: 1,
            }),
            token_exp: Some(future_exp),
        };
        assert!(!revalidate_viewer(&mut rev_viewer, Some(&rev_repo), None).await);

        // 4) Usuario activo con cambio de rol -> aceptado y rol actualizado
        let mut promoted = revoked_user;
        promoted.role = UserRole::Teacher;
        promoted.token_version = 1;
        let role_repo: Arc<dyn UserRepository> = Arc::new(StubUserRepo { user: Some(promoted) });
        let mut role_viewer = WsViewer {
            user: Some(AuthUser {
                user_id,
                email: "u@example.com".into(),
                role: "STUDENT".into(),
                scope: None,
                issued_at: 1,
                token_version: 1,
            }),
            token_exp: Some(future_exp),
        };
        assert!(revalidate_viewer(&mut role_viewer, Some(&role_repo), None).await);
        assert_eq!(role_viewer.user.unwrap().role, "TEACHER");
    }
}
