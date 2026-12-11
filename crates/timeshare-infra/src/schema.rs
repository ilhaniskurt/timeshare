//! The JSON Schema of `timeshare.toml`, for editor completion and validation.

use serde_json::{Map, Value, json};
use timeshare_app::runtime::RuntimeRegistry;

const NAME_PATTERN: &str = "^[A-Za-z0-9_-]+$";

/// A Draft 2020-12 schema. A service is `oneOf` the runtimes in `registry`.
pub fn json_schema(registry: &RuntimeRegistry) -> Value {
    let strings = json!({"type": "array", "items": {"type": "string"}});
    let string_map = json!({"type": "object", "additionalProperties": {"type": "string"}});
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "timeshare.toml",
        "type": "object",
        "required": ["name"],
        "additionalProperties": false,
        "properties": {
            "name": {"type": "string", "pattern": NAME_PATTERN},
            "capabilities": {
                "type": "object",
                "propertyNames": {"pattern": NAME_PATTERN},
                "additionalProperties": {"$ref": "#/$defs/capability"},
            },
            "services": {
                "type": "object",
                "propertyNames": {"pattern": NAME_PATTERN},
                "additionalProperties": {"$ref": "#/$defs/service"},
            },
            "profiles": {
                "type": "object",
                "additionalProperties": {"$ref": "#/$defs/profile"},
            },
            "variants": {
                "type": "object",
                "propertyNames": {"pattern": NAME_PATTERN},
                "additionalProperties": {"$ref": "#/$defs/variant"},
                "description": "Named sets of overrides for the services of the project.",
            },
        },
        "$defs": {
            "capability": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "description": {"type": "string"},
                    "limit": {"type": "integer", "minimum": 1, "default": 1},
                },
            },
            "profile": {
                "type": "object",
                "required": ["services"],
                "additionalProperties": false,
                "properties": {
                    "services": strings,
                    "mode": {"enum": ["here", "auto", "shared"], "default": "here"},
                },
            },
            "variant": variant_schema(),
            "variant_service": variant_service_schema(),
            "ready": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "http": {"type": "string"},
                    "tcp": {"type": "boolean"},
                    "timeout_s": {"type": "integer", "minimum": 1},
                    "insecure_tls": {"type": "boolean"},
                },
            },
            "without": {
                "type": "object",
                "additionalProperties": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {"env": string_map, "args": strings},
                },
            },
            "service": {"oneOf": registry
                .names()
                .into_iter()
                .filter_map(|name| registry.get(name))
                .map(|adapter| runtime_variant(adapter.name(), &adapter.entry_schema()))
                .collect::<Vec<_>>()},
        },
    })
}

fn variant_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "linger": {"type": "string", "description": "How long an instance of this variant without holders stays up, e.g. \"1m\". Without it, 2m (the agent_linger of the user config), whoever started it."},
            "services": {
                "type": "object",
                "propertyNames": {"pattern": NAME_PATTERN},
                "additionalProperties": {"$ref": "#/$defs/variant_service"},
            },
        },
    })
}

fn variant_service_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "env": {"type": "object", "additionalProperties": {"type": "string"}},
            "args": {"type": "array", "items": {"type": "string"}},
            "env_file": {"type": "string", "minLength": 1, "description": "A file of KEY=VALUE lines: absolute, `~/...` or relative to the project root. The place for a secret."},
        },
    })
}

fn common_properties() -> Map<String, Value> {
    let strings = json!({"type": "array", "items": {"type": "string"}});
    let Value::Object(map) = json!({
        "enabled": {"type": "boolean", "default": true},
        "preferred_port": {"type": "integer", "minimum": 1, "maximum": 65535},
        "max_instances": {"type": "integer", "minimum": 1},
        "linger": {"type": "string", "description": "How long an instance without holders stays up, e.g. \"10m\". Without it, an instance that a person started stays up 10m and one that an agent started 2m (user config: [defaults] linger and agent_linger). An instance in a variant does not use this key."},
        "guard": {"type": "array", "items": {"type": "string", "pattern": "^\\S+$"}, "description": "Script paths that agents must not run directly."},
        "ready": {"$ref": "#/$defs/ready"},
        "capabilities": strings,
        "without": {"$ref": "#/$defs/without"},
        "depends_on": strings,
        "start_order": {"type": "integer", "minimum": 0, "maximum": 65535, "description": "Launch rank within one checkout: a service with a lower number starts first and equal numbers start together. A service must not have a lower number than a service it depends on (when both have one)."},
        "env": {"type": "object", "additionalProperties": {"type": "string"}},
        "args": strings,
        "scheme": {"enum": ["http", "https"]},
        "inputs": strings,
        "respect_gitignore": {"type": "boolean", "default": true},
        "input_groups": {"type": "object", "additionalProperties": strings},
    }) else {
        unreachable!("an object literal")
    };
    map
}

/// One runtime's service shape: its `runtime` const, the common keys and its own keys.
fn runtime_variant(name: &str, entry_schema: &Value) -> Value {
    let mut properties = Map::new();
    properties.insert("runtime".into(), json!({"const": name}));
    properties.extend(common_properties());
    if let Some(own) = entry_schema["properties"].as_object() {
        properties.extend(own.clone());
    }
    let mut required = vec![json!("runtime")];
    required.extend(
        entry_schema["required"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
    );
    let mut variant = json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    });
    if let (Some(not), Some(object)) = (entry_schema.get("not"), variant.as_object_mut()) {
        object.insert("not".into(), not.clone());
    }
    variant
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_toml::{
        CAPABILITY_KEYS, COMMON_SERVICE_KEYS, PROFILE_KEYS, READY_KEYS, TOGGLE_KEYS, TOP_KEYS,
        VARIANT_KEYS, VARIANT_SERVICE_KEYS,
    };

    fn sorted(keys: &[&str]) -> Vec<String> {
        let mut keys: Vec<String> = keys.iter().map(|k| (*k).to_owned()).collect();
        keys.sort();
        keys
    }

    /// The sorted property names of the schema object at `pointer`.
    fn properties_at(schema: &Value, pointer: &str) -> Vec<String> {
        let mut keys: Vec<String> = schema
            .pointer(pointer)
            .and_then(Value::as_object)
            .map_or_else(Vec::new, |o| o.keys().cloned().collect());
        keys.sort();
        keys
    }

    #[test]
    fn each_table_of_the_schema_matches_the_loader_keys() {
        let schema = json_schema(&RuntimeRegistry::new());
        let tables = [
            ("/properties", &TOP_KEYS[..]),
            ("/$defs/capability/properties", &CAPABILITY_KEYS[..]),
            ("/$defs/profile/properties", &PROFILE_KEYS[..]),
            ("/$defs/ready/properties", &READY_KEYS[..]),
            ("/$defs/variant/properties", &VARIANT_KEYS[..]),
            (
                "/$defs/variant_service/properties",
                &VARIANT_SERVICE_KEYS[..],
            ),
            (
                "/$defs/without/additionalProperties/properties",
                &TOGGLE_KEYS[..],
            ),
        ];
        for (pointer, loader_keys) in tables {
            assert_eq!(
                properties_at(&schema, pointer),
                sorted(loader_keys),
                "{pointer}"
            );
        }
    }

    #[test]
    fn common_properties_match_the_loader_keys() {
        let mut schema_keys: Vec<String> = common_properties().keys().cloned().collect();
        schema_keys.push("runtime".into());
        schema_keys.sort();
        let mut loader_keys: Vec<String> = COMMON_SERVICE_KEYS.map(String::from).into();
        loader_keys.sort();
        assert_eq!(schema_keys, loader_keys);
    }
}
