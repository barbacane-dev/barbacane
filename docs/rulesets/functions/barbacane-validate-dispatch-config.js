// AUTO-GENERATED from plugins/*/config-schema.json — do not edit by hand.
// Regenerate: node docs/rulesets/generate.mjs

const schemas = {
  "fire-and-forget": {
    required: ["url"],
    properties: {
      url: { type: "string" },
      timeout_ms: { type: "integer", minimum: 1, maximum: 60000 },
      response: { type: "object", clientVisible: true },
    },
    additionalProperties: false,
  },

  "http-upstream": {
    required: [],
    properties: {
      url: { type: "string" },
      endpoints: { type: "array" },
      retries: { type: "integer", minimum: 0 },
      path: { type: "string" },
      timeout: { type: "number", maximum: 60 },
      tls: { type: "object" },
    },
    additionalProperties: false,
  },

  "kafka": {
    required: ["brokers","topic"],
    properties: {
      brokers: { type: "string" },
      topic: { type: "string" },
      key: { type: "string" },
      ack_response: { type: "object", clientVisible: true },
      include_metadata: { type: "boolean" },
      tls: { type: "boolean" },
      headers_from_request: { type: "array" },
    },
    additionalProperties: false,
  },

  "lambda": {
    required: ["url"],
    properties: {
      url: { type: "string" },
      timeout: { type: "number", minimum: 1, maximum: 60 },
      pass_through_headers: { type: "boolean" },
    },
    additionalProperties: false,
  },

  "mock": {
    required: [],
    properties: {
      status: { type: "integer", minimum: 200, maximum: 599 },
      body: { type: "string", clientVisible: true },
      headers: { type: "object", clientVisible: true },
      content_type: { type: "string", clientVisible: true },
    },
    additionalProperties: false,
  },

  "nats": {
    required: ["url","subject"],
    properties: {
      url: { type: "string" },
      subject: { type: "string" },
      ack_response: { type: "object", clientVisible: true },
      headers_from_request: { type: "array" },
    },
    additionalProperties: false,
  },

  "s3": {
    required: ["access_key_id","secret_access_key","region"],
    properties: {
      access_key_id: { type: "string" },
      secret_access_key: { type: "string", writeOnly: true },
      session_token: { type: "string", writeOnly: true },
      region: { type: "string" },
      endpoint: { type: "string" },
      force_path_style: { type: "boolean" },
      bucket: { type: "string" },
      bucket_param: { type: "string", clientVisible: true },
      key_param: { type: "string", clientVisible: true },
      fallback_key: { type: "string" },
      query_params: { type: "array" },
      timeout: { type: "number", maximum: 60 },
      tls: { type: "object" },
    },
    additionalProperties: false,
  },

  "ws-upstream": {
    required: ["url"],
    properties: {
      url: { type: "string" },
      connect_timeout: { type: "number", minimum: 0.1, maximum: 30 },
      path: { type: "string" },
    },
    additionalProperties: false,
  },
};

function getSchema() {
  return {
    name: "barbacane-validate-dispatch-config",
    description:
      "Validates x-barbacane-dispatch.config against the dispatcher plugin schema",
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

  const schema = schemas[pluginName];
  if (!schema) return []; // unknown plugin handled by enumeration rule

  if (!config && schema.required.length === 0) return [];
  if (!config && schema.required.length > 0) {
    return [{
      message: `Dispatcher "${pluginName}" requires a config object with fields: ${schema.required.join(", ")}.`,
    }];
  }

  if (!config) return [];

  const results = [];
  for (const field of schema.required) {
    if (config[field] === undefined || config[field] === null) {
      results.push({
        message: `Dispatcher "${pluginName}" requires config field "${field}".`,
      });
    }
  }

  if (schema.additionalProperties === false && schema.properties) {
    const allowed = Object.keys(schema.properties);
    for (const key of Object.keys(config)) {
      if (!allowed.includes(key)) {
        results.push({
          message: `Unknown config field "${key}" for dispatcher "${pluginName}". Allowed fields: ${allowed.join(", ")}.`,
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
          message: `Config field "${key}" for dispatcher "${pluginName}" is a secret; use an env:// or file:// reference instead of a plaintext literal so it is not baked into the artifact.`,
        });
      }

      // A field whose value reaches the client cannot take a reference: the
      // operator's environment would be sent to clients. Mirrors compiler E1076.
      if (prop.clientVisible) {
        const reference = referenceAt(value, prop.clientVisible);
        if (reference) {
          results.push({
            message: `Config field "${key}" for dispatcher "${pluginName}" reaches the client, so it cannot hold the reference "${reference}"; write the value itself.`,
          });
          continue;
        }
      }

      if (typeof value === "string" && (value.startsWith("env://") || value.startsWith("file://"))) {
        continue;
      }

      if (!checkType(value, prop.type)) {
        results.push({
          message: `Config field "${key}" for dispatcher "${pluginName}" must be of type "${prop.type}", got "${typeof value}".`,
        });
        continue;
      }

      if (prop.minimum !== undefined && typeof value === "number" && value < prop.minimum) {
        results.push({
          message: `Config field "${key}" for dispatcher "${pluginName}" must be >= ${prop.minimum}.`,
        });
      }

      if (prop.maximum !== undefined && typeof value === "number" && value > prop.maximum) {
        results.push({
          message: `Config field "${key}" for dispatcher "${pluginName}" must be <= ${prop.maximum}.`,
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
