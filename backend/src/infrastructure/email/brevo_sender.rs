use async_trait::async_trait;
use reqwest::Client;
use serde::Serialize;

use crate::domain::{
    errors::DomainError,
    ports::email_sender::{EmailMessage, EmailSender},
};

const BREVO_EMAIL_ENDPOINT: &str = "https://api.brevo.com/v3/smtp/email";

#[derive(Clone)]
pub struct BrevoEmailSender {
    client: Client,
    api_key: String,
    sender_email: String,
    sender_name: String,
    allow_test_emails: bool,
}

impl BrevoEmailSender {
    pub fn new(
        api_key: String,
        sender_email: String,
        sender_name: String,
        allow_test_emails: bool,
    ) -> Self {
        Self {
            client: Client::new(),
            api_key: api_key.trim().to_string(),
            sender_email: sender_email.trim().to_string(),
            sender_name: sender_name.trim().to_string(),
            allow_test_emails,
        }
    }

    fn is_test_recipient(email: &str) -> bool {
        email.trim().to_ascii_lowercase().ends_with(".test")
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BrevoEmailRequest {
    sender: BrevoSender,
    to: Vec<BrevoRecipient>,
    subject: String,
    text_content: String,
    html_content: String,
}

#[derive(Serialize)]
struct BrevoSender {
    email: String,
    name: String,
}

#[derive(Serialize)]
struct BrevoRecipient {
    email: String,
    name: String,
}

#[async_trait]
impl EmailSender for BrevoEmailSender {
    async fn send(&self, message: EmailMessage) -> Result<(), DomainError> {
        let EmailMessage {
            to_email,
            to_name,
            subject,
            text_content,
            html_content,
        } = message;

        if Self::is_test_recipient(&to_email) {
            if !self.allow_test_emails {
                return Err(DomainError::BadRequest(
                    "Los correos de prueba (.test) están deshabilitados en este entorno"
                        .to_string(),
                ));
            }
            tracing::info!(
                target_email = %to_email,
                "Destino .test detectado (ALLOW_TEST_EMAILS=true); se omite el envío real con Brevo"
            );
            println!("================ CORREO SIMULADO (.test) ================");
            println!("Para:    {}", to_email);
            if let Some(name) = to_name.as_deref() {
                if !name.trim().is_empty() {
                    println!("Nombre:  {}", name);
                }
            }
            println!("Asunto:  {}", subject);
            println!("---------------------- Contenido ----------------------");
            println!("{}", text_content);
            println!("=======================================================");
            return Ok(());
        }

        if self.api_key.is_empty() {
            return Err(DomainError::Internal(
                "Brevo no está configurado: falta BREVO_API_KEY".to_string(),
            ));
        }

        if self.sender_email.is_empty() {
            return Err(DomainError::Internal(
                "Brevo no está configurado: falta BREVO_SENDER_EMAIL".to_string(),
            ));
        }

        let sender_name = if self.sender_name.is_empty() {
            self.sender_email.clone()
        } else {
            self.sender_name.clone()
        };

        let recipient_name = to_name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| to_email.clone());

        let html_content = html_content.unwrap_or_else(|| text_content.clone());

        let payload = BrevoEmailRequest {
            sender: BrevoSender {
                email: self.sender_email.clone(),
                name: sender_name,
            },
            to: vec![BrevoRecipient {
                email: to_email.clone(),
                name: recipient_name,
            }],
            subject,
            text_content,
            html_content,
        };

        let response = self
            .client
            .post(BREVO_EMAIL_ENDPOINT)
            .header("api-key", self.api_key.as_str())
            .json(&payload)
            .send()
            .await
            .map_err(|error| {
                DomainError::Internal(format!("No se pudo conectar con Brevo: {error}"))
            })?;

        let status = response.status();
        if !status.is_success() {
            let response_body = response.text().await.unwrap_or_default();
            return Err(DomainError::Internal(format!(
                "Brevo respondió con estado {status}: {response_body}"
            )));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::BrevoEmailSender;

    #[test]
    fn test_is_test_recipient_matches_test_tld() {
        assert!(BrevoEmailSender::is_test_recipient("admin@example.test"));
        assert!(BrevoEmailSender::is_test_recipient("ADMIN@EXAMPLE.TEST"));
        assert!(!BrevoEmailSender::is_test_recipient("admin@example.com"));
        assert!(!BrevoEmailSender::is_test_recipient(
            "admin@example.test.mx"
        ));
    }
}
