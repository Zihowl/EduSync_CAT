use async_graphql::{Error as GqlError, MergedObject, Schema};

use crate::domain::errors::DomainError;

use super::{
    mutations::{
        auth_mutation::AuthMutation, backup_mutation::BackupMutation,
        building_mutation::BuildingMutation,
        classroom_mutation::ClassroomMutation,
        collaboration_mutation::CollaborationMutation, config_mutation::ConfigMutation,
        file_mutation::FileMutation,
        group_mutation::GroupMutation, schedule_mutation::ScheduleMutation,
        subject_mutation::SubjectMutation, teacher_mutation::TeacherMutation,
        user_mutation::UserMutation,
    },
    queries::{
        audit_log_query::AuditLogQuery, auth_query::AuthQuery, backup_query::BackupQuery,
        building_query::BuildingQuery, classroom_query::ClassroomQuery,
        collaboration_query::CollaborationQuery, config_query::ConfigQuery,
        file_query::FileQuery,
        group_query::GroupQuery, schedule_query::ScheduleQuery,
        subject_query::SubjectQuery, teacher_query::TeacherQuery, user_query::UserQuery,
    },
    realtime::RealtimeSubscription,
};

#[derive(MergedObject, Default)]
pub struct MergedQuery(
    AuditLogQuery,
    AuthQuery,
    UserQuery,
    CollaborationQuery,
    ConfigQuery,
    TeacherQuery,
    SubjectQuery,
    BuildingQuery,
    ClassroomQuery,
    GroupQuery,
    ScheduleQuery,
    BackupQuery,
    FileQuery,
);

#[derive(MergedObject, Default)]
pub struct MergedMutation(
    AuthMutation,
    UserMutation,
    CollaborationMutation,
    ConfigMutation,
    TeacherMutation,
    SubjectMutation,
    BuildingMutation,
    ClassroomMutation,
    GroupMutation,
    ScheduleMutation,
    BackupMutation,
    FileMutation,
);

pub type AppSchema = Schema<MergedQuery, MergedMutation, RealtimeSubscription>;

pub fn to_gql_error(err: DomainError) -> GqlError {
    match err {
        DomainError::Internal(detail) => {
            tracing::error!(error = %detail, "Error interno en resolver GraphQL");
            GqlError::new("Error interno del servidor")
        }
        other => GqlError::new(other.msg()),
    }
}

pub fn build_schema(
) -> async_graphql::SchemaBuilder<MergedQuery, MergedMutation, RealtimeSubscription> {
    Schema::build(
        MergedQuery::default(),
        MergedMutation::default(),
        RealtimeSubscription::default(),
    )
    .limit_depth(12)
    .limit_complexity(200)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_gql_error_redacts_internal_details() {
        let err = to_gql_error(DomainError::Internal(
            "password authentication failed for user postgres".into(),
        ));
        assert_eq!(err.message, "Error interno del servidor");

        let bad = to_gql_error(DomainError::BadRequest("Campo inválido".into()));
        assert_eq!(bad.message, "Campo inválido");
    }
}
