-- Endurecimiento de seguridad:
-- 1) token_version para revocación exacta de JWT sin depender de granularidad de segundos ni relojes.
--    Los JWT legados sin claim `tv` se deserializan a 0 y quedan rechazados frente a token_version >= 1.
-- 2) encrypted_size en user_files para separar el tamaño original declarado del tamaño cifrado real.

ALTER TABLE users
    ADD COLUMN IF NOT EXISTS token_version INTEGER NOT NULL DEFAULT 1;

ALTER TABLE user_files
    ADD COLUMN IF NOT EXISTS encrypted_size BIGINT NOT NULL DEFAULT 0;

UPDATE user_files
SET encrypted_size = octet_length(ciphertext)
WHERE encrypted_size = 0;
