-- Each deploy of a project takes the next number, and, when the control plane
-- signs artifacts, a signature over the project, the number and the artifact,
-- which a data plane checks before it downloads the artifact.
ALTER TABLE projects ADD COLUMN deployment_sequence BIGINT NOT NULL DEFAULT 0;
ALTER TABLE projects ADD COLUMN deployment_signature TEXT;
