//! OpenAPI 3.x and AsyncAPI 3.x spec parser.
//!
//! Reads YAML/JSON specs, extracts `paths`, `servers`, and `x-barbacane-*`
//! vendor extensions. Auto-detects the format from root `openapi` or `asyncapi` field.

pub mod error;
pub mod model;
pub mod parser;

pub use error::ParseError;
pub use model::attach_reachable_defs;
pub use model::{
    ApiSpec, AsyncAction, Channel, ContentSchema, DispatchConfig, Message, MiddlewareConfig,
    Operation, Parameter, RequestBody, ResponseContent, SecurityRequirement, SecurityScheme,
    SpecFormat,
};
pub use parser::{
    for_each_schema_ref, parse_named_spec, parse_spec, parse_spec_file, read_spec_file,
};
pub(crate) use parser::{pointer_escape, pointer_unescape};
