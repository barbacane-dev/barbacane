#!/usr/bin/env node
// Generates vacuum validator JS files from plugins/*/config-schema.json.
// Usage: node docs/rulesets/generate.mjs

import { readFileSync, writeFileSync, readdirSync } from "fs";
import { join, dirname } from "path";
import { fileURLToPath } from "url";

// ---------------------------------------------------------------------------
// Helper functions
// ---------------------------------------------------------------------------

function formatSchemas(schemas) {
  const entries = Object.entries(schemas).map(([name, s]) => {
    const props = Object.entries(s.properties)
      .map(([k, v]) => {
        const parts = [`type: "${v.type}"`];
        if (v.minimum !== undefined) parts.push(`minimum: ${v.minimum}`);
        if (v.maximum !== undefined) parts.push(`maximum: ${v.maximum}`);
        if (v.writeOnly) parts.push(`writeOnly: true`);
        if (v.clientVisible) parts.push(`clientVisible: ${JSON.stringify(v.clientVisible)}`);
        return `      ${k}: { ${parts.join(", ")} },`;
      })
      .join("\n");
    return [
      `  "${name}": {`,
      `    required: ${JSON.stringify(s.required)},`,
      `    properties: {`,
      props,
      `    },`,
      `    additionalProperties: ${s.additionalProperties},`,
      `  },`,
    ].join("\n");
  });
  return entries.join("\n\n");
}

function buildValidatorJS(kind, ruleName, description, schemas) {
  return `// AUTO-GENERATED from plugins/*/config-schema.json — do not edit by hand.
// Regenerate: node docs/rulesets/generate.mjs

const schemas = {
${formatSchemas(schemas)}
};

function getSchema() {
  return {
    name: "${ruleName}",
    description:
      "${description}",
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

// The first reference at the places \`visible\` marks as reaching the client:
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
${kind === "Middleware" ? `
  // An entry with \`enabled: false\` runs no plugin, so it has no config to check.
  if (input.enabled === false) return [];
` : ""}
  const schema = schemas[pluginName];
  if (!schema) return []; // unknown plugin handled by enumeration rule

  if (!config && schema.required.length === 0) return [];
  if (!config && schema.required.length > 0) {
    return [{
      message: \`${kind} "\${pluginName}" requires a config object with fields: \${schema.required.join(", ")}.\`,
    }];
  }

  if (!config) return [];

  const results = [];
  for (const field of schema.required) {
    if (config[field] === undefined || config[field] === null) {
      results.push({
        message: \`${kind} "\${pluginName}" requires config field "\${field}".\`,
      });
    }
  }

  if (schema.additionalProperties === false && schema.properties) {
    const allowed = Object.keys(schema.properties);
    for (const key of Object.keys(config)) {
      if (!allowed.includes(key)) {
        results.push({
          message: \`Unknown config field "\${key}" for ${kind.toLowerCase()} "\${pluginName}". Allowed fields: \${allowed.join(", ")}.\`,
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
          message: \`Config field "\${key}" for ${kind.toLowerCase()} "\${pluginName}" is a secret; use an env:// or file:// reference instead of a plaintext literal so it is not baked into the artifact.\`,
        });
      }

      // A field whose value reaches the client cannot take a reference: the
      // operator's environment would be sent to clients. Mirrors compiler E1076.
      if (prop.clientVisible) {
        const reference = referenceAt(value, prop.clientVisible);
        if (reference) {
          results.push({
            message: \`Config field "\${key}" for ${kind.toLowerCase()} "\${pluginName}" reaches the client, so it cannot hold the reference "\${reference}"; write the value itself.\`,
          });
          continue;
        }
      }

      if (typeof value === "string" && (value.startsWith("env://") || value.startsWith("file://"))) {
        continue;
      }

      if (!checkType(value, prop.type)) {
        results.push({
          message: \`Config field "\${key}" for ${kind.toLowerCase()} "\${pluginName}" must be of type "\${prop.type}", got "\${typeof value}".\`,
        });
        continue;
      }

      if (prop.minimum !== undefined && typeof value === "number" && value < prop.minimum) {
        results.push({
          message: \`Config field "\${key}" for ${kind.toLowerCase()} "\${pluginName}" must be >= \${prop.minimum}.\`,
        });
      }

      if (prop.maximum !== undefined && typeof value === "number" && value > prop.maximum) {
        results.push({
          message: \`Config field "\${key}" for ${kind.toLowerCase()} "\${pluginName}" must be <= \${prop.maximum}.\`,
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
`;
}

// Where a property's value reaches the client, from the schema's
// x-barbacane-client-visible marks: true for the whole value, or a map of the
// nested properties ("[]" for array items) that do.
function clientVisible(node) {
  if (!node || typeof node !== "object") return undefined;
  if (node["x-barbacane-client-visible"] === true) return true;
  const nested = {};
  for (const [key, child] of Object.entries(node.properties || {})) {
    const visible = clientVisible(child);
    if (visible) nested[key] = visible;
  }
  const items = clientVisible(node.items);
  if (items) nested["[]"] = items;
  return Object.keys(nested).length ? nested : undefined;
}

function replaceEnum(yaml, rulePattern, names) {
  const enumBlock = names.map((n) => `          - ${n}`).join("\n");
  const re = new RegExp(
    `(${rulePattern}[\\s\\S]*?values:\\n)((?: {10}- .+\\n)+)`,
    "g"
  );
  return yaml.replace(re, `$1${enumBlock}\n`);
}

// ---------------------------------------------------------------------------
// Scan plugins
// ---------------------------------------------------------------------------

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "../..");
const PLUGINS = join(ROOT, "plugins");
const FUNCTIONS = join(dirname(fileURLToPath(import.meta.url)), "functions");

const dispatchers = {};
const middlewares = {};
const authPlugins = [];

for (const name of readdirSync(PLUGINS).sort()) {
  const dir = join(PLUGINS, name);
  let toml, schema;
  try {
    toml = readFileSync(join(dir, "plugin.toml"), "utf8");
    schema = JSON.parse(readFileSync(join(dir, "config-schema.json"), "utf8"));
  } catch { continue; }

  const type = toml.match(/^type\s*=\s*"(\w+)"/m)?.[1];
  if (!type) continue;
  if (/^category\s*=\s*"authentication"/m.test(toml)) authPlugins.push(name);

  const simplified = {
    required: schema.required || [],
    properties: {},
    additionalProperties: schema.additionalProperties !== false,
  };
  for (const [k, v] of Object.entries(schema.properties || {})) {
    const prop = { type: v.type };
    if (v.minimum !== undefined) prop.minimum = v.minimum;
    if (v.maximum !== undefined) prop.maximum = v.maximum;
    if (v.writeOnly === true) prop.writeOnly = true;
    const visible = clientVisible(v);
    if (visible) prop.clientVisible = visible;
    simplified.properties[k] = prop;
  }

  if (type === "dispatcher") dispatchers[name] = simplified;
  else if (type === "middleware") middlewares[name] = simplified;
}

// ---------------------------------------------------------------------------
// Generate validator JS files
// ---------------------------------------------------------------------------

const dispatchJS = buildValidatorJS(
  "Dispatcher",
  "barbacane-validate-dispatch-config",
  "Validates x-barbacane-dispatch.config against the dispatcher plugin schema",
  dispatchers,
);

const middlewareJS = buildValidatorJS(
  "Middleware",
  "barbacane-validate-middleware-config",
  "Validates middleware config against the plugin's JSON Schema",
  middlewares,
);

writeFileSync(join(FUNCTIONS, "barbacane-validate-dispatch-config.js"), dispatchJS);
writeFileSync(join(FUNCTIONS, "barbacane-validate-middleware-config.js"), middlewareJS);

// The authentication plugins the enabled: false rules know, from each plugin.toml's category.
const disabledFn = join(FUNCTIONS, "barbacane-disabled-middlewares.js");
const disabledJS = readFileSync(disabledFn, "utf8").replace(
  /(\/\/ BEGIN GENERATED AUTH PLUGINS\n)[\s\S]*?(\/\/ END GENERATED AUTH PLUGINS)/,
  `$1const AUTH_PLUGINS = ${JSON.stringify(authPlugins)};\n$2`,
);
writeFileSync(disabledFn, disabledJS);

// ---------------------------------------------------------------------------
// Update barbacane.yaml enums
// ---------------------------------------------------------------------------

let ruleset = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "barbacane.yaml"), "utf8");

const dispatchNames = Object.keys(dispatchers);
const middlewareNames = Object.keys(middlewares);

const dispatchList = dispatchNames.join(", ");
ruleset = ruleset.replace(
  /Dispatcher plugin must be one of: [^"]+/,
  `Dispatcher plugin must be one of: ${dispatchList}.`
);

ruleset = replaceEnum(ruleset, "barbacane-dispatch-known-plugin:", dispatchNames);
ruleset = replaceEnum(ruleset, "barbacane-middleware-known-plugin:", middlewareNames);
ruleset = replaceEnum(ruleset, "barbacane-op-middleware-known-plugin:", middlewareNames);

writeFileSync(join(dirname(fileURLToPath(import.meta.url)), "barbacane.yaml"), ruleset);

console.log(`Generated dispatch validator (${dispatchNames.length} dispatchers: ${dispatchList})`);
console.log(`Generated middleware validator (${middlewareNames.length} middlewares: ${middlewareNames.join(", ")})`);
console.log("Updated barbacane.yaml enums");
console.log(`Updated authentication plugins (${authPlugins.join(", ")})`);
