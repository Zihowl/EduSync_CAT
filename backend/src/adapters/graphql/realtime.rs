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
        let viewer = ctx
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
                        // Verifica expiración del JWT en conexiones autenticadas
                        if let Some(exp) = st.viewer.token_exp {
                            if Utc::now().timestamp() >= exp {
                                return None;
                            }
                        }

                        // Revalida estado activo, token_version y rol periódicamente
                        if let (Some(current_user), Some(repo)) =
                            (st.viewer.user.clone(), st.user_repo.as_ref())
                        {
                            if st.last_checked.elapsed() >= recheck_interval {
                                let fresh = match st.auth_cache.as_ref() {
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
                                        None => fetch_and_validate_user(
                                            repo,
                                            st.auth_cache.as_ref(),
                                            &current_user,
                                        )
                                        .await,
                                    },
                                    None => {
                                        fetch_and_validate_user(repo, None, &current_user).await
                                    }
                                };
                                match fresh {
                                    Some(updated) => {
                                        st.viewer.user = Some(updated);
                                        st.last_checked = Instant::now();
                                    }
                                    None => return None,
                                }
                            }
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
}
