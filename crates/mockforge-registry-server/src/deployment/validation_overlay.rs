use mockforge_openapi::OpenApiSpec;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const CONFIG_KEY: &str = "validation_overlay";
pub(crate) const MAX_ENTRIES: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ValidationOverlayEntry {
    pub schema: String,
    pub property: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_enum: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relax_format: Option<bool>,
}

pub(crate) fn entries_from_config(
    config_json: &Value,
) -> Result<Vec<ValidationOverlayEntry>, String> {
    let Some(stored) = config_json.get(CONFIG_KEY) else {
        return Ok(Vec::new());
    };
    let entries: Vec<ValidationOverlayEntry> = serde_json::from_value(stored.clone())
        .map_err(|_| "validation_overlay must be a list of overlay entries".to_string())?;
    validate_shape(&entries)?;
    Ok(entries)
}

fn validate_shape(entries: &[ValidationOverlayEntry]) -> Result<(), String> {
    if entries.len() > MAX_ENTRIES {
        return Err(format!("validation overlay may contain at most {MAX_ENTRIES} entries"));
    }
    for (index, entry) in entries.iter().enumerate() {
        let at = format!("validation overlay entry {}", index + 1);
        if entry.schema.trim().is_empty() {
            return Err(format!("{at}: schema may not be empty"));
        }
        if entry.property.trim().is_empty() {
            return Err(format!("{at}: property may not be empty"));
        }
        match (&entry.add_enum, entry.relax_format) {
            (Some(values), None) => {
                if values.is_empty() {
                    return Err(format!("{at}: add_enum must contain at least one value"));
                }
                if values
                    .iter()
                    .any(|value| !(value.is_string() || value.is_number() || value.is_boolean()))
                {
                    return Err(format!(
                        "{at}: add_enum values must be strings, numbers or booleans"
                    ));
                }
            }
            (None, Some(true)) => {}
            (None, Some(false)) => {
                return Err(format!("{at}: relax_format must be true when present"));
            }
            (None, None) => {
                return Err(format!("{at}: either add_enum or relax_format is required"));
            }
            (Some(_), Some(_)) => {
                return Err(format!("{at}: add_enum and relax_format are alternatives"));
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_entries(
    entries: &[ValidationOverlayEntry],
    document: &Value,
) -> Result<(), String> {
    validate_shape(entries)?;
    for (index, entry) in entries.iter().enumerate() {
        let at = format!("validation overlay entry {}", index + 1);
        let schema = document
            .get("components")
            .and_then(|components| components.get("schemas"))
            .and_then(|schemas| schemas.get(entry.schema.as_str()))
            .ok_or_else(|| format!("{at}: schema '{}' does not exist", entry.schema))?;
        let property_value = schema
            .get("properties")
            .and_then(|properties| properties.get(entry.property.as_str()))
            .ok_or_else(|| {
                format!(
                    "{at}: property '{}' does not exist on schema '{}'",
                    entry.property, entry.schema
                )
            })?;
        let property = property_value.as_object().ok_or_else(|| {
            format!("{at}: property '{}' must be an inline schema object", entry.property)
        })?;
        if let Some(values) = entry.add_enum.as_ref() {
            if !property.get("enum").is_some_and(Value::is_array) {
                return Err(format!(
                    "{at}: property '{}' does not declare an enum",
                    entry.property
                ));
            }
            if let Some(property_type) = property.get("type").and_then(Value::as_str) {
                if !matches!(property_type, "string" | "integer" | "number" | "boolean") {
                    return Err(format!(
                        "{at}: property '{}' type '{property_type}' is not a supported scalar type",
                        entry.property
                    ));
                }
                for value in values {
                    let integer = value.as_i64().is_some()
                        || value.as_u64().is_some()
                        || value.as_f64().is_some_and(|number| number.fract() == 0.0);
                    let matches = match property_type {
                        "string" => value.is_string(),
                        "integer" => integer,
                        "number" => value.is_number(),
                        "boolean" => value.is_boolean(),
                        _ => false,
                    };
                    if !matches {
                        return Err(format!(
                            "{at}: value {value} does not match property type '{property_type}'"
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn apply_entries(document: &mut Value, entries: &[ValidationOverlayEntry]) {
    for entry in entries {
        let Some(property) = document
            .get_mut("components")
            .and_then(|components| components.get_mut("schemas"))
            .and_then(|schemas| schemas.get_mut(entry.schema.as_str()))
            .and_then(|schema| schema.get_mut("properties"))
            .and_then(|properties| properties.get_mut(entry.property.as_str()))
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        if let Some(values) = entry.add_enum.as_ref() {
            if let Some(enumeration) = property.get_mut("enum").and_then(Value::as_array_mut) {
                enumeration.extend(values.iter().cloned());
            }
        }
        if entry.relax_format == Some(true) {
            property.remove("format");
        }
    }
}

pub(crate) fn spec_with_validation_overlay(
    spec: &OpenApiSpec,
    entries: &[ValidationOverlayEntry],
) -> Result<Option<OpenApiSpec>, String> {
    if entries.is_empty() {
        return Ok(None);
    }
    let Some(mut document) = spec.raw_document.clone() else {
        return Err("validation overlay requires the original OpenAPI document".to_string());
    };
    validate_entries(entries, &document)?;
    apply_entries(&mut document, entries);
    OpenApiSpec::from_json(document)
        .map(Some)
        .map_err(|error| format!("validation overlay specification is invalid: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn document() -> Value {
        json!({
            "components": {
                "schemas": {
                    "Claim": {
                        "type": "object",
                        "properties": {
                            "status": {"type": "string", "enum": ["open", "closed"]},
                            "created": {"type": "string", "format": "date-time"},
                            "count": {"type": "integer", "enum": [1, 2]}
                        }
                    }
                }
            }
        })
    }

    fn parse_entries(value: Value) -> Vec<ValidationOverlayEntry> {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn validation_overlay_entries_extend_enums_and_remove_formats() {
        let entries = parse_entries(json!([
            {"schema": "Claim", "property": "status", "add_enum": ["delinquent"]},
            {"schema": "Claim", "property": "created", "relax_format": true},
            {"schema": "Claim", "property": "count", "add_enum": [3]}
        ]));
        let mut document = document();
        validate_entries(&entries, &document).unwrap();
        apply_entries(&mut document, &entries);

        let properties = &document["components"]["schemas"]["Claim"]["properties"];
        assert_eq!(properties["status"]["enum"], json!(["open", "closed", "delinquent"]));
        assert!(properties["created"].get("format").is_none());
        assert_eq!(properties["count"]["enum"], json!([1, 2, 3]));
    }

    #[test]
    fn validation_overlay_rejects_an_unknown_schema() {
        let entries = parse_entries(json!([
            {"schema": "Missing", "property": "status", "add_enum": ["delinquent"]}
        ]));
        assert!(validate_entries(&entries, &document()).is_err());
    }

    #[test]
    fn validation_overlay_rejects_an_unknown_property() {
        let entries = parse_entries(json!([
            {"schema": "Claim", "property": "missing", "add_enum": ["delinquent"]}
        ]));
        assert!(validate_entries(&entries, &document()).is_err());
    }

    #[test]
    fn validation_overlay_rejects_add_enum_on_a_non_enum_property() {
        let entries = parse_entries(json!([
            {"schema": "Claim", "property": "created", "add_enum": ["yesterday"]}
        ]));
        assert!(validate_entries(&entries, &document()).is_err());
    }

    #[test]
    fn validation_overlay_rejects_values_of_the_wrong_type() {
        let entries = parse_entries(json!([
            {"schema": "Claim", "property": "status", "add_enum": [7]}
        ]));
        assert!(validate_entries(&entries, &document()).is_err());
    }

    #[test]
    fn validation_overlay_rejects_more_than_200_entries() {
        let entry = ValidationOverlayEntry {
            schema: "Claim".to_string(),
            property: "status".to_string(),
            add_enum: Some(vec![json!("delinquent")]),
            relax_format: None,
        };
        let entries = vec![entry; MAX_ENTRIES + 1];
        assert!(validate_entries(&entries, &document()).is_err());
    }
}
