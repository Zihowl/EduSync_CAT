-- Flag is_dummy para igualar la estabilidad de token y cooldown entre
-- correos existentes e inexistentes en Register y RequestPasswordReset.

ALTER TABLE pending_registrations
    ADD COLUMN IF NOT EXISTS is_dummy BOOLEAN NOT NULL DEFAULT FALSE;

ALTER TABLE password_resets
    ADD COLUMN IF NOT EXISTS is_dummy BOOLEAN NOT NULL DEFAULT FALSE;
