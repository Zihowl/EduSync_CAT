use std::{pin::Pin, sync::Arc};

use async_graphql::{Context, Enum, SimpleObject, Subscription};
use futures_util::stream::{self, Stream};
use tokio::sync::broadcast;

use crate::adapters::auth::middleware::{require_auth, AuthUser};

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
        let user = require_auth(ctx)?;
        let broadcaster = ctx.data_unchecked::<Arc<RealtimeBroadcaster>>().clone();
        let receiver = broadcaster.subscribe();

        Ok(Box::pin(stream::unfold(
            (receiver, user),
            |(mut receiver, user)| async move {
                loop {
                    match receiver.recv().await {
                        Ok(event) => {
                            let filtered = filter_scopes_for_user(&event.scopes, &user);
                            if filtered.is_empty() {
                                continue;
                            }
                            return Some((RealtimeEvent { scopes: filtered }, (receiver, user)));
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                }
            },
        )))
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

        let student = filter_scopes_for_user(&all, &make_user("STUDENT"));
        assert_eq!(
            student,
            vec![RealtimeScope::Schedules, RealtimeScope::Collaboration]
        );

        let admin = filter_scopes_for_user(&all, &make_user("ADMIN_HORARIOS"));
        assert!(admin.contains(&RealtimeScope::Users));
        assert!(!admin.contains(&RealtimeScope::AuditLogs));

        let super_admin = filter_scopes_for_user(&all, &make_user("SUPER_ADMIN"));
        assert_eq!(super_admin.len(), all.len());
    }
}
