ALTER TABLE hosted_mocks
    ADD COLUMN IF NOT EXISTS service_id UUID NULL REFERENCES services(id) ON DELETE SET NULL;

ALTER TABLE hosted_mocks
    ADD COLUMN IF NOT EXISTS service_revision TEXT NULL;

CREATE INDEX IF NOT EXISTS idx_hosted_mocks_service_id
    ON hosted_mocks(service_id)
    WHERE service_id IS NOT NULL;
