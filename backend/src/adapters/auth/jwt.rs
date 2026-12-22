use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};

use crate::domain::errors::DomainError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JwtClaims {
    pub sub: String,
    pub email: String,
    pub role: String,
    pub exp: i64,
    /// Momento de emisión (epoch seconds). Permite invalidar tokens previos a
    /// un cambio de credenciales. `default` para tolerar tokens sin el campo.
    #[serde(default)]
    pub iat: i64,
    /// Alcance acotado del token. `None` = sesión completa. Es opcional para
    /// mantener compatibilidad con tokens emitidos antes de este campo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Versión de sesión del usuario. Debe coincidir con `users.token_version`.
    /// Los tokens legados sin `tv` se deserializan a `0` para quedar rechazados
    /// frente a `users.token_version >= 1`.
    #[serde(default = "default_token_version")]
    pub tv: i32,
}

fn default_token_version() -> i32 {
    0
}

#[allow(dead_code)]
pub fn encode_jwt(claims: &JwtClaims, secret: &str) -> Result<String, DomainError> {
    encode(
        &Header::default(),
        claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(|e| DomainError::Internal(format!("Error al codificar JWT: {e}")))
}

pub fn decode_jwt(token: &str, secret: &str) -> Result<JwtClaims, DomainError> {
    decode::<JwtClaims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &Validation::default(),
    )
    .map(|d| d.claims)
    .map_err(|_| DomainError::Unauthorized("Token inválido".to_string()))
}
