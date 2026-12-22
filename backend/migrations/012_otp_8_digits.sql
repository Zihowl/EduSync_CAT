-- Ampliar códigos OTP de 6 a 8 dígitos y evitar carreras en el cooldown
-- garantizando una única solicitud pendiente por correo (case-insensitive).

ALTER TABLE pending_registrations
    ALTER COLUMN verification_code TYPE VARCHAR(8);

ALTER TABLE password_resets
    ALTER COLUMN verification_code TYPE VARCHAR(8);

CREATE UNIQUE INDEX IF NOT EXISTS pending_registrations_lower_email_uidx
    ON pending_registrations (lower(email));

CREATE UNIQUE INDEX IF NOT EXISTS password_resets_lower_email_uidx
    ON password_resets (lower(email));
