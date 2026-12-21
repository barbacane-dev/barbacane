//! Project initialization API handlers.

use axum::{http::StatusCode, Json};
use serde::{Deserialize, Serialize};

use crate::error::ProblemDetails;

/// Request body for project initialization.
#[derive(Debug, Deserialize)]
pub struct InitRequest {
    /// Project/API name (used in spec title).
    pub name: String,
    /// Template to use: "basic" or "minimal".
    #[serde(default = "default_template")]
    pub template: String,
    /// Optional description for the API.
    pub description: Option<String>,
    /// Optional API version.
    #[serde(default = "default_version")]
    pub version: String,
}

fn default_template() -> String {
    "basic".to_string()
}

fn default_version() -> String {
    "1.0.0".to_string()
}

/// A file in the generated project.
#[derive(Debug, Serialize)]
pub struct ProjectFile {
    /// File path relative to project root.
    pub path: String,
    /// File content.
    pub content: String,
}

/// Response containing generated project files.
#[derive(Debug, Serialize)]
pub struct InitResponse {
    /// Generated files.
    pub files: Vec<ProjectFile>,
    /// Next steps for the user.
    pub next_steps: Vec<String>,
}

/// POST /init - Generate project files from template.
pub async fn init_project(
    Json(req): Json<InitRequest>,
) -> Result<(StatusCode, Json<InitResponse>), ProblemDetails> {
    // Validate template
    if req.template != "basic" && req.template != "minimal" {
        return Err(ProblemDetails::bad_request(format!(
            "Unknown template '{}'. Use 'basic' or 'minimal'.",
            req.template
        )));
    }

    // Validate name
    if req.name.trim().is_empty() {
        return Err(ProblemDetails::bad_request("Project name cannot be empty"));
    }

    let description = req
        .description
        .unwrap_or_else(|| format!("A Barbacane-powered API for {}", req.name));

    // The CLI's `barbacane init` also writes a .gitignore; this does not.
    let files = vec![
        ProjectFile {
            path: "barbacane.yaml".to_string(),
            content: generate_manifest(),
        },
        ProjectFile {
            path: "api.yaml".to_string(),
            content: generate_spec(&req.name, &req.version, &description, &req.template),
        },
    ];

    let next_steps = vec![
        "Download and extract the project files".to_string(),
        format!(
            "Download the mock plugin the spec uses: curl -L --create-dirs -o plugins/mock.wasm \
             https://github.com/barbacane-dev/barbacane/releases/download/v{}/mock.wasm",
            env!("CARGO_PKG_VERSION")
        ),
        "Edit api.yaml to define your API routes".to_string(),
        "Run it locally: barbacane dev (compiles, serves on 127.0.0.1:8080 and reloads on change)"
            .to_string(),
        "For production, compile with BARBACANE_SIGNING_KEY set and serve with \
         BARBACANE_TRUSTED_PUBKEY: see the getting started guide"
            .to_string(),
    ];

    Ok((StatusCode::OK, Json(InitResponse { files, next_steps })))
}

fn slug(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

fn generate_manifest() -> String {
    r#"# Barbacane project manifest
plugins:
  mock:
    path: ./plugins/mock.wasm
"#
    .to_string()
}

/// `value` as a double-quoted YAML scalar. A JSON string is one, with every
/// character that could end it or start new structure escaped.
fn yaml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn generate_spec(name: &str, version: &str, description: &str, template: &str) -> String {
    if template == "minimal" {
        format!(
            r#"openapi: "3.1.0"
info:
  title: {name}
  version: {version}
  description: {description}

servers:
  - url: http://localhost:8080
    description: Local development

paths:
  /health:
    get:
      summary: Health check
      operationId: healthCheck
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
          body: '{{"status": "ok"}}'
          headers:
            Content-Type: application/json
      responses:
        "200":
          description: Service is healthy
"#,
            name = yaml_string(name),
            version = yaml_string(version),
            description = yaml_string(description),
        )
    } else {
        // Basic template with more examples
        format!(
            r#"openapi: "3.1.0"
info:
  title: {name}
  version: {version}
  description: {description}

servers:
  - url: http://localhost:8080
    description: Local development

paths:
  /health:
    get:
      summary: Health check
      operationId: healthCheck
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
          body: '{{"status": "ok"}}'
          headers:
            Content-Type: application/json
      responses:
        "200":
          description: Service is healthy
          content:
            application/json:
              schema:
                type: object
                properties:
                  status:
                    type: string
                    example: ok

  /users:
    get:
      summary: List users
      operationId: listUsers
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
          body: '{{"users": []}}'
          headers:
            Content-Type: application/json
      parameters:
        - name: limit
          in: query
          schema:
            type: integer
            minimum: 1
            maximum: 100
            default: 10
      responses:
        "200":
          description: List of users
          content:
            application/json:
              schema:
                type: object
                properties:
                  users:
                    type: array
                    items:
                      $ref: '#/components/schemas/User'

    post:
      summary: Create user
      operationId: createUser
      x-barbacane-dispatch:
        name: mock
        config:
          status: 201
          body: '{{"id": "user-123", "message": "Created"}}'
          headers:
            Content-Type: application/json
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/CreateUserRequest'
      responses:
        "201":
          description: User created
        "400":
          description: Invalid request

  /users/{{id}}:
    get:
      summary: Get user by ID
      operationId: getUser
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
          body: '{{"id": "user-123", "name": "John Doe", "email": "john@example.com"}}'
          headers:
            Content-Type: application/json
      parameters:
        - name: id
          in: path
          required: true
          schema:
            type: string
      responses:
        "200":
          description: User details
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/User'
        "404":
          description: User not found

components:
  schemas:
    User:
      type: object
      properties:
        id:
          type: string
        name:
          type: string
        email:
          type: string
          format: email

    CreateUserRequest:
      type: object
      required:
        - name
        - email
      properties:
        name:
          type: string
          minLength: 1
        email:
          type: string
          format: email
"#,
            name = yaml_string(name),
            version = yaml_string(version),
            description = yaml_string(description),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name, version or description stays the one scalar it was given,
    /// whatever YAML it contains.
    #[test]
    fn the_name_version_and_description_stay_scalars() {
        let name = "Shop\ninjected: true\n  # \"quoted\" 'single' {flow}: [x]";
        let version = "1.0\" injected";
        let description = "desc: with: colons\n- list";
        for template in ["basic", "minimal"] {
            let spec = generate_spec(name, version, description, template);
            let doc: serde_json::Value =
                barbacane_compiler::yaml::from_str(&spec).expect("valid YAML");
            assert_eq!(doc["info"]["title"], name, "{template}");
            assert_eq!(doc["info"]["version"], version, "{template}");
            assert_eq!(doc["info"]["description"], description, "{template}");
            assert!(doc.get("injected").is_none(), "{template}: {spec}");
        }
    }

    /// The generated manifest declares every plugin the generated spec uses,
    /// so the project compiles once the plugin is downloaded (E1040 otherwise).
    #[test]
    fn the_manifest_declares_every_plugin_the_spec_uses() {
        let manifest: serde_json::Value =
            barbacane_compiler::yaml::from_str(&generate_manifest()).expect("valid YAML");
        for template in ["basic", "minimal"] {
            let spec = barbacane_compiler::parse_spec(&generate_spec("Shop", "1.0", "d", template))
                .expect("a valid spec");
            for plugin in barbacane_compiler::extract_plugin_names(&[spec]) {
                assert!(
                    manifest["plugins"].get(&plugin).is_some(),
                    "{template}: the manifest does not declare {plugin}"
                );
            }
        }
    }
}
