    use serde_json::json;

    use super::*;

    #[test]
    fn collapses_ref_oneof_of_consts_into_enum_and_shrinks_payload() {
        let mut schema = json!({
            "type": "object",
            "$defs": {
                "CacheCommand": {
                    "description": "Enum for command",
                    "oneOf": [
                        {"description": "List all cached entries", "type": "string", "const": "list"},
                        {"description": "Clear all cached entries", "type": "string", "const": "clear"},
                        {"description": "Inspect cache statistics", "type": "string", "const": "stats"},
                        {"description": "Prune expired entries", "type": "string", "const": "prune"}
                    ]
                }
            },
            "properties": {
                "command": {"description": "The command", "$ref": "#/$defs/CacheCommand"}
            },
            "required": ["command"]
        });
        let before_len = serde_json::to_string(&schema).expect("before").len();

        assert!(collapse_const_unions(&mut schema));
        let after_len = serde_json::to_string(&schema).expect("after").len();
        assert!(
            after_len < before_len,
            "expected collapsed schema ({after_len} B) to be smaller than original ({before_len} B)"
        );

        assert!(schema.get("$defs").is_none(), "$defs should be inlined");
        let command = &schema["properties"]["command"];
        assert_eq!(command["type"], "string");
        assert_eq!(command["enum"], json!(["list", "clear", "stats", "prune"]));
        let desc = command["description"].as_str().expect("merged description");
        assert!(desc.contains("The command"));
        assert!(desc.contains("list: List all cached entries"));
        assert!(desc.contains("clear: Clear all cached entries"));
    }

    #[test]
    fn collapses_inline_anyof_of_consts() {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "mode": {
                    "anyOf": [
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "b"}
                    ]
                }
            }
        });

        assert!(normalize_input_schema(&mut schema));
        assert_eq!(schema["properties"]["mode"]["type"], "string");
        assert_eq!(schema["properties"]["mode"]["enum"], json!(["a", "b"]));
    }

    #[test]
    fn leaves_nullable_enum_ref_and_data_carrying_unions_untouched() {
        let mut nullable = json!({
            "type": "object",
            "$defs": {
                "Align": {"type": "string", "enum": ["left", "right"]}
            },
            "properties": {
                "alignment": {
                    "description": "Text alignment",
                    "anyOf": [
                        {"$ref": "#/$defs/Align"},
                        {"type": "null"}
                    ]
                }
            }
        });
        collapse_const_unions(&mut nullable);
        let align = &nullable["properties"]["alignment"];
        assert!(align.get("anyOf").is_some(), "nullable anyOf preserved");
        assert!(align.get("enum").is_none(), "must not flatten to enum");

        let mut data_union = json!({
            "type": "object",
            "properties": {
                "value": {
                    "anyOf": [
                        {"type": "number"},
                        {"type": "object", "properties": {"label": {"type": "string"}}}
                    ]
                }
            }
        });
        let before = data_union.clone();
        collapse_const_unions(&mut data_union);
        assert_eq!(data_union, before);
    }

    #[test]
    fn keeps_defs_referenced_only_from_other_kept_defs() {
        let mut schema = json!({
            "type": "object",
            "$defs": {
                "Mode": {
                    "oneOf": [
                        {"type": "string", "const": "fast", "description": "Fast"},
                        {"type": "string", "const": "slow", "description": "Slow"}
                    ]
                },
                "Outer": {
                    "type": "object",
                    "properties": {"inner": {"$ref": "#/$defs/Inner"}}
                },
                "Inner": {
                    "type": "object",
                    "properties": {"x": {"type": "number"}}
                },
                "Dead": {
                    "type": "string",
                    "enum": ["unused"]
                }
            },
            "properties": {
                "mode": {"$ref": "#/$defs/Mode"},
                "outer": {"$ref": "#/$defs/Outer"}
            },
            "required": ["mode", "outer"]
        });

        assert!(collapse_const_unions(&mut schema));
        assert_eq!(
            schema["properties"]["mode"]["enum"],
            json!(["fast", "slow"])
        );
        assert_eq!(schema["properties"]["outer"]["$ref"], "#/$defs/Outer");
        assert!(schema["$defs"]["Inner"].is_object());
        assert!(schema["$defs"].get("Mode").is_none());
        assert!(schema["$defs"].get("Dead").is_none());
    }

    #[test]
    fn respects_sibling_constraints_and_duplicate_consts() {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "locked": {
                    "enum": ["a"],
                    "oneOf": [
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "b"}
                    ]
                },
                "double": {
                    "oneOf": [
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "b"}
                    ],
                    "anyOf": [
                        {"type": "string", "const": "b"},
                        {"type": "string", "const": "c"}
                    ]
                },
                "dupOne": {
                    "oneOf": [
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "a"}
                    ]
                },
                "dupAny": {
                    "anyOf": [
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "b"}
                    ]
                }
            }
        });
        let locked_before = schema["properties"]["locked"].clone();
        let dup_one_before = schema["properties"]["dupOne"].clone();
        assert!(collapse_const_unions(&mut schema));
        assert_eq!(schema["properties"]["locked"], locked_before);
        assert_eq!(schema["properties"]["double"]["enum"], json!(["a", "b"]));
        assert!(schema["properties"]["double"].get("anyOf").is_some());
        assert_eq!(schema["properties"]["dupOne"], dup_one_before);
        assert_eq!(schema["properties"]["dupAny"]["enum"], json!(["a", "b"]));
    }

    #[test]
    fn preserves_ref_siblings_when_inlining_and_keeps_conflicts() {
        let mut schema = json!({
            "type": "object",
            "$defs": {
                "Mode": {
                    "oneOf": [
                        {"type": "string", "const": "safe"},
                        {"type": "string", "const": "fast"}
                    ]
                }
            },
            "properties": {
                "mode": {"$ref": "#/$defs/Mode", "default": "safe", "description": "The mode"},
                "locked": {"$ref": "#/$defs/Mode", "enum": ["safe"]}
            }
        });
        assert!(collapse_const_unions(&mut schema));
        let mode = &schema["properties"]["mode"];
        assert_eq!(mode["default"], "safe");
        assert_eq!(mode["enum"], json!(["safe", "fast"]));
        assert!(mode.get("$ref").is_none());
        let locked = &schema["properties"]["locked"];
        assert_eq!(locked["$ref"], "#/$defs/Mode");
        assert_eq!(locked["enum"], json!(["safe"]));
        assert_eq!(schema["$defs"]["Mode"]["enum"], json!(["safe", "fast"]));
    }

    #[test]
    fn keeps_defs_for_exotic_reference_forms_and_skips_multi_token_inline() {
        let mut schema = json!({
            "$id": "https://example.com/tool",
            "type": "object",
            "$defs": {
                "Mode": {
                    "oneOf": [
                        {"type": "string", "const": "fast"},
                        {"type": "string", "const": "slow"}
                    ]
                },
                "Nested": {
                    "type": "object",
                    "properties": {"value": {"type": "string"}}
                },
                "A/properties/value": {"type": "string", "enum": ["collide"]},
                "Mode Name": {"type": "object"},
                "Encoded": {"type": "object"},
                "Dynamic": {"type": "object"},
                "Legacy": {"type": "object"},
                "Absolute": {"type": "object"},
                "Tricky": {"type": "object"}
            },
            "properties": {
                "mode": {"$ref": "#/$defs/Mode"},
                "value": {"$ref": "#/$defs/Nested/properties/value"},
                "collide": {"$ref": "#/$defs/A/properties/value"},
                "name": {"$ref": "#/$defs/Mode%20Name"},
                "encoded": {"$ref": "#/%24defs/Encoded"},
                "dynamic": {"$dynamicRef": "#/$defs/Dynamic"},
                "legacy": {"$recursiveRef": "#/$defs/Legacy"},
                "absolute": {"$ref": "https://example.com/tool#/$defs/Absolute"},
                "tricky": {"$ref": "https://example.com/tool%23x#/%24defs/Tricky"}
            }
        });
        assert!(collapse_const_unions(&mut schema));
        assert!(schema["$defs"].get("Mode").is_none());
        assert_eq!(
            schema["properties"]["collide"]["$ref"],
            "#/$defs/A/properties/value"
        );
        for def in [
            "Nested",
            "Mode Name",
            "Encoded",
            "Dynamic",
            "Legacy",
            "Absolute",
            "Tricky",
        ] {
            assert!(schema["$defs"][def].is_object(), "{def} must survive");
        }
    }

    #[test]
    fn keeps_identity_bearing_and_dialect_redeclaring_defs() {
        let mut schema = json!({
            "type": "object",
            "$defs": {
                "Anchored": {"$anchor": "anchored", "type": "string", "enum": ["x", "y"]},
                "NestedAnchor": {
                    "type": "string",
                    "enum": ["x", "y"],
                    "allOf": [{"$anchor": "mode"}]
                },
                "Draft04": {
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "type": "string",
                    "enum": ["safe", "fast"]
                },
                "Plain": {
                    "oneOf": [
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "b"}
                    ]
                }
            },
            "properties": {
                "anchored": {"$ref": "#anchored"},
                "nested": {"$ref": "#/$defs/NestedAnchor"},
                "draft04": {"$ref": "#/$defs/Draft04", "const": "safe"},
                "plain": {"$ref": "#/$defs/Plain"}
            }
        });
        assert!(collapse_const_unions(&mut schema));
        assert_eq!(schema["properties"]["anchored"]["$ref"], "#anchored");
        assert_eq!(
            schema["properties"]["nested"]["$ref"],
            "#/$defs/NestedAnchor"
        );
        assert_eq!(schema["properties"]["draft04"]["$ref"], "#/$defs/Draft04");
        assert!(schema["$defs"]["Anchored"].is_object());
        assert!(schema["$defs"]["NestedAnchor"].is_object());
        assert!(schema["$defs"]["Draft04"].is_object());
        assert_eq!(schema["properties"]["plain"]["enum"], json!(["a", "b"]));
    }

    #[test]
    fn skips_inlining_inside_nested_id_resources() {
        let mut schema = json!({
            "type": "object",
            "$defs": {
                "Mode": {
                    "oneOf": [
                        {"type": "string", "const": "fast"},
                        {"type": "string", "const": "slow"}
                    ]
                }
            },
            "properties": {
                "mode": {"$ref": "#/$defs/Mode"},
                "embedded": {
                    "$id": "https://example.com/embedded",
                    "$defs": {"Mode": {"type": "string", "enum": ["other"]}},
                    "properties": {"inner": {"$ref": "#/$defs/Mode"}}
                }
            }
        });
        assert!(collapse_const_unions(&mut schema));
        assert_eq!(
            schema["properties"]["mode"]["enum"],
            json!(["fast", "slow"])
        );
        assert_eq!(
            schema["properties"]["embedded"]["properties"]["inner"]["$ref"],
            "#/$defs/Mode"
        );
    }

    #[test]
    fn leaves_instance_data_untouched() {
        let mut schema = json!({
            "type": "object",
            "$defs": {
                "Mode": {
                    "oneOf": [
                        {"type": "string", "const": "fast"},
                        {"type": "string", "const": "slow"}
                    ]
                }
            },
            "properties": {
                "mode": {"$ref": "#/$defs/Mode"},
                "config": {
                    "type": "object",
                    "default": {"$ref": "#/$defs/Mode"},
                    "examples": [{"oneOf": [{"type": "string", "const": "fast"}]}],
                    "const": {"oneOf": [{"type": "string", "const": "fast"}]},
                    "enum": [{"oneOf": [{"type": "string", "const": "fast"}]}]
                }
            }
        });
        assert!(collapse_const_unions(&mut schema));
        assert_eq!(
            schema["properties"]["mode"],
            json!({"type": "string", "enum": ["fast", "slow"]})
        );
        assert_eq!(
            schema["properties"]["config"]["default"],
            json!({"$ref": "#/$defs/Mode"})
        );
        assert_eq!(
            schema["properties"]["config"]["examples"],
            json!([{"oneOf": [{"type": "string", "const": "fast"}]}])
        );
        assert_eq!(
            schema["properties"]["config"]["const"],
            json!({"oneOf": [{"type": "string", "const": "fast"}]})
        );
        assert_eq!(
            schema["properties"]["config"]["enum"],
            json!([{"oneOf": [{"type": "string", "const": "fast"}]}])
        );
    }
