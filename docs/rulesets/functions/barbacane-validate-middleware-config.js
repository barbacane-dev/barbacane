// AUTO-GENERATED from plugins/*/config-schema.json — do not edit by hand.
// Regenerate: node docs/rulesets/generate.mjs

const schemas = {
  "acl": {
    required: [],
    properties: {
      allow: { type: "array" },
      deny: { type: "array" },
      allow_consumers: { type: "array" },
      deny_consumers: { type: "array" },
      consumer_groups: { type: "object" },
      message: { type: "string", clientVisible: true },
      hide_consumer_in_errors: { type: "boolean" },
    },
    additionalProperties: false,
  },

  "apikey-auth": {
    required: [],
    properties: {
      key_location: { type: "string" },
      header_name: { type: "string" },
      query_param: { type: "string" },
      forward_key: { type: "boolean" },
      keys: { type: "array" },
    },
    additionalProperties: false,
  },

  "basic-auth": {
    required: [],
    properties: {
      realm: { type: "string", clientVisible: true },
      strip_credentials: { type: "boolean" },
      credentials: { type: "array" },
    },
    additionalProperties: false,
  },

  "bot-detection": {
    required: [],
    properties: {
      deny: { type: "array" },
      allow: { type: "array" },
      block_empty_ua: { type: "boolean" },
      message: { type: "string", clientVisible: true },
      status: { type: "integer", minimum: 100, maximum: 599 },
    },
    additionalProperties: false,
  },

  "cache": {
    required: [],
    properties: {
      ttl: { type: "integer", minimum: 1, maximum: 86400 },
      vary: { type: "array" },
      methods: { type: "array" },
      cacheable_status: { type: "array" },
    },
    additionalProperties: false,
  },

  "cel": {
    required: ["expression"],
    properties: {
      expression: { type: "string" },
      deny_message: { type: "string", clientVisible: true },
      on_match: { type: "object", clientVisible: {"deny":true} },
    },
    additionalProperties: false,
  },

  "correlation-id": {
    required: [],
    properties: {
      header_name: { type: "string", clientVisible: true },
      generate_if_missing: { type: "boolean" },
      trust_incoming: { type: "boolean" },
      include_in_response: { type: "boolean" },
    },
    additionalProperties: false,
  },

  "cors": {
    required: ["allowed_origins"],
    properties: {
      allowed_origins: { type: "array" },
      allowed_methods: { type: "array", clientVisible: true },
      allowed_headers: { type: "array", clientVisible: true },
      expose_headers: { type: "array", clientVisible: true },
      max_age: { type: "integer", minimum: 0 },
      allow_credentials: { type: "boolean" },
    },
    additionalProperties: false,
  },

  "http-log": {
    required: ["endpoint"],
    properties: {
      endpoint: { type: "string" },
      method: { type: "string" },
      timeout_ms: { type: "integer", minimum: 100, maximum: 10000 },
      content_type: { type: "string" },
      include_headers: { type: "boolean" },
      redact_headers: { type: "array" },
      redact_query_params: { type: "array" },
      include_body: { type: "boolean" },
      custom_fields: { type: "object" },
    },
    additionalProperties: false,
  },

  "ip-restriction": {
    required: [],
    properties: {
      allow: { type: "array" },
      deny: { type: "array" },
      message: { type: "string", clientVisible: true },
      status: { type: "integer", minimum: 100, maximum: 599 },
    },
    additionalProperties: false,
  },

  "jwt-auth": {
    required: [],
    properties: {
      issuer: { type: "string" },
      audience: { type: "string" },
      clock_skew_seconds: { type: "integer", minimum: 0 },
      skip_signature_validation: { type: "boolean" },
      groups_claim: { type: "string" },
      groups_claim_separator: { type: "string" },
      public_key_jwk: { type: "object" },
    },
    additionalProperties: false,
  },

  "ldap-auth": {
    required: ["url","user_base_dn"],
    properties: {
      url: { type: "string" },
      bind_dn: { type: "string" },
      bind_password: { type: "string", writeOnly: true },
      starttls: { type: "boolean" },
      allow_plaintext: { type: "boolean" },
      user_base_dn: { type: "string" },
      user_filter: { type: "string" },
      user_attr: { type: "string" },
      group_attr: { type: "string" },
      group_name_attr: { type: "string" },
      group_base_dn: { type: "string" },
      group_filter: { type: "string" },
      group_name_from_dn: { type: "boolean" },
      required_groups: { type: "array" },
      timeout: { type: "number" },
      cache_ttl_seconds: { type: "integer", minimum: 0 },
      realm: { type: "string", clientVisible: true },
      strip_credentials: { type: "boolean" },
    },
    additionalProperties: false,
  },

  "oauth2-auth": {
    required: ["introspection_endpoint","client_id","client_secret"],
    properties: {
      introspection_endpoint: { type: "string" },
      client_id: { type: "string" },
      client_secret: { type: "string", writeOnly: true },
      required_scopes: { type: "string" },
      audience: { type: "string" },
      timeout: { type: "number", maximum: 60 },
    },
    additionalProperties: false,
  },

  "observability": {
    required: [],
    properties: {
      latency_slo_ms: { type: "integer", minimum: 1 },
      detailed_request_logs: { type: "boolean" },
      detailed_response_logs: { type: "boolean" },
      emit_latency_histogram: { type: "boolean" },
    },
    additionalProperties: false,
  },

  "oidc-auth": {
    required: ["issuer_url"],
    properties: {
      issuer_url: { type: "string" },
      audience: { type: "string" },
      required_scopes: { type: "string" },
      issuer_override: { type: "string" },
      clock_skew_seconds: { type: "integer", minimum: 0 },
      jwks_refresh_seconds: { type: "integer", minimum: 10 },
      timeout: { type: "number", maximum: 60 },
      allow_query_token: { type: "boolean" },
      groups_claim: { type: "string" },
      groups_claim_separator: { type: "string" },
    },
    additionalProperties: false,
  },

  "opa-authz": {
    required: ["opa_url"],
    properties: {
      opa_url: { type: "string" },
      timeout: { type: "number", maximum: 60 },
      include_body: { type: "boolean" },
      include_claims: { type: "boolean" },
      exclude_headers: { type: "array" },
      deny_message: { type: "string", clientVisible: true },
    },
    additionalProperties: false,
  },

  "rate-limit": {
    required: ["quota","window"],
    properties: {
      quota: { type: "integer", minimum: 1 },
      window: { type: "integer", minimum: 1 },
      policy_name: { type: "string", clientVisible: true },
      partition_key: { type: "string" },
      fail_open: { type: "boolean" },
    },
    additionalProperties: false,
  },

  "redirect": {
    required: ["rules"],
    properties: {
      status_code: { type: "integer" },
      preserve_query: { type: "boolean" },
      rules: { type: "array", clientVisible: {"[]":{"target":true}} },
    },
    additionalProperties: false,
  },

  "request-size-limit": {
    required: [],
    properties: {
      max_bytes: { type: "integer", minimum: 0 },
      check_content_length: { type: "boolean" },
    },
    additionalProperties: false,
  },

  "request-transformer": {
    required: [],
    properties: {
      headers: { type: "object" },
      querystring: { type: "object" },
      path: { type: "object" },
      body: { type: "object" },
      skip_if_empty: { type: "boolean" },
    },
    additionalProperties: false,
  },

  "response-transformer": {
    required: [],
    properties: {
      status: { type: "object" },
      headers: { type: "object", clientVisible: true },
      body: { type: "object", clientVisible: true },
    },
    additionalProperties: false,
  },
};

function getSchema() {
  return {
    name: "barbacane-validate-middleware-config",
    description:
      "Validates middleware config against the plugin's JSON Schema",
  };
}

// The first env:// or file:// reference within a value, at any depth.
function referenceIn(value) {
  if (typeof value === "string") {
    return value.startsWith("env://") || value.startsWith("file://") ? value : null;
  }
  const items = Array.isArray(value)
    ? value
    : value && typeof value === "object"
      ? Object.values(value)
      : [];
  for (const item of items) {
    const found = referenceIn(item);
    if (found) return found;
  }
  return null;
}

// The first reference at the places `visible` marks as reaching the client:
// true for the whole value, or a map of property names ("[]" for array items).
function referenceAt(value, visible) {
  if (visible === true) return referenceIn(value);
  if (Array.isArray(value)) {
    if (!visible["[]"]) return null;
    for (const item of value) {
      const found = referenceAt(item, visible["[]"]);
      if (found) return found;
    }
    return null;
  }
  if (!value || typeof value !== "object") return null;
  for (const [key, nested] of Object.entries(visible)) {
    if (key === "[]" || value[key] === undefined) continue;
    const found = referenceAt(value[key], nested);
    if (found) return found;
  }
  return null;
}

function runRule(input) {
  if (!input || typeof input !== "object") return [];

  const pluginName = input.name;
  const config = input.config;

  if (!pluginName) return [];

  // An entry with `enabled: false` runs no plugin, so it has no config to check.
  if (input.enabled === false) return [];

  const schema = schemas[pluginName];
  if (!schema) return []; // unknown plugin handled by enumeration rule

  if (!config && schema.required.length === 0) return [];
  if (!config && schema.required.length > 0) {
    return [{
      message: `Middleware "${pluginName}" requires a config object with fields: ${schema.required.join(", ")}.`,
    }];
  }

  if (!config) return [];

  const results = [];
  for (const field of schema.required) {
    if (config[field] === undefined || config[field] === null) {
      results.push({
        message: `Middleware "${pluginName}" requires config field "${field}".`,
      });
    }
  }

  if (schema.additionalProperties === false && schema.properties) {
    const allowed = Object.keys(schema.properties);
    for (const key of Object.keys(config)) {
      if (!allowed.includes(key)) {
        results.push({
          message: `Unknown config field "${key}" for middleware "${pluginName}". Allowed fields: ${allowed.join(", ")}.`,
        });
      }
    }
  }

  if (schema.properties) {
    for (const [key, prop] of Object.entries(schema.properties)) {
      const value = config[key];
      if (value === undefined || value === null) continue;

      // Secret fields (writeOnly in config-schema.json) must not be plaintext
      // literals — they would be baked into the artifact. Mirrors compiler E1070.
      if (
        prop.writeOnly &&
        typeof value === "string" &&
        value.length > 0 &&
        !value.startsWith("env://") &&
        !value.startsWith("file://")
      ) {
        results.push({
          message: `Config field "${key}" for middleware "${pluginName}" is a secret; use an env:// or file:// reference instead of a plaintext literal so it is not baked into the artifact.`,
        });
      }

      // A field whose value reaches the client cannot take a reference: the
      // operator's environment would be sent to clients. Mirrors compiler E1076.
      if (prop.clientVisible) {
        const reference = referenceAt(value, prop.clientVisible);
        if (reference) {
          results.push({
            message: `Config field "${key}" for middleware "${pluginName}" reaches the client, so it cannot hold the reference "${reference}"; write the value itself.`,
          });
          continue;
        }
      }

      if (typeof value === "string" && (value.startsWith("env://") || value.startsWith("file://"))) {
        continue;
      }

      if (!checkType(value, prop.type)) {
        results.push({
          message: `Config field "${key}" for middleware "${pluginName}" must be of type "${prop.type}", got "${typeof value}".`,
        });
        continue;
      }

      if (prop.minimum !== undefined && typeof value === "number" && value < prop.minimum) {
        results.push({
          message: `Config field "${key}" for middleware "${pluginName}" must be >= ${prop.minimum}.`,
        });
      }

      if (prop.maximum !== undefined && typeof value === "number" && value > prop.maximum) {
        results.push({
          message: `Config field "${key}" for middleware "${pluginName}" must be <= ${prop.maximum}.`,
        });
      }
    }
  }

  return results;
}

function checkType(value, expectedType) {
  switch (expectedType) {
    case "string":
      return typeof value === "string";
    case "number":
      return typeof value === "number";
    case "integer":
      return typeof value === "number" && Number.isInteger(value);
    case "boolean":
      return typeof value === "boolean";
    case "object":
      return typeof value === "object" && !Array.isArray(value);
    case "array":
      return Array.isArray(value);
    default:
      return false;
  }
}
