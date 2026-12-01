-- A project's deployed artifact cannot be deleted on its own; it goes with
-- its project. NO ACTION is checked at the end of the statement, so deleting
-- the project, which deletes its artifacts, passes.
ALTER TABLE projects DROP CONSTRAINT projects_deployed_artifact_id_fkey;
ALTER TABLE projects ADD CONSTRAINT projects_deployed_artifact_id_fkey
    FOREIGN KEY (deployed_artifact_id) REFERENCES artifacts(id);
