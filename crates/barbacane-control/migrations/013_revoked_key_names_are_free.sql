-- A key name is unique among a project's keys that are not revoked, so a new
-- key may take the name of one that was.
ALTER TABLE api_keys DROP CONSTRAINT api_keys_project_id_name_key;
CREATE UNIQUE INDEX idx_api_keys_live_name ON api_keys(project_id, name) WHERE revoked_at IS NULL;
