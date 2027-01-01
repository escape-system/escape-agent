
    #[test]
    fn leaves_declared_draft00_to_04_and_embedded_legacy_untouched() {
        for dialect in [
            "http://json-schema.org/draft-00/schema#",
            "http://json-schema.org/draft-01/schema#",
            "http://json-schema.org/draft-02/schema#",
            "http://json-schema.org/draft-03/schema#",
            "http://json-schema.org/draft-04/schema#",
        ] {
            let mut schema = json!({
                "$schema": dialect,
                "type": "object",
                "properties": {
                    "mode": {
                        "oneOf": [
                            {"type": "string", "const": "fast"},
                            {"type": "string", "const": "slow"}
                        ]
                    }
                }
            });
            let before = schema.clone();
            assert!(!collapse_const_unions(&mut schema), "dialect {dialect}");
            assert_eq!(schema, before);
        }

        let mut mixed = json!({
            "type": "object",
            "properties": {
                "mode": {
                    "oneOf": [
                        {"type": "string", "const": "fast"},
                        {"type": "string", "const": "slow"}
                    ]
                },
                "embedded": {
                    "$id": "https://example.com/legacy",
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "properties": {
                        "inner": {
                            "oneOf": [
                                {"type": "string", "const": "a"},
                                {"type": "string", "const": "b"}
                            ]
                        }
                    }
                }
            }
        });
        let embedded_before = mixed["properties"]["embedded"].clone();
        assert!(collapse_const_unions(&mut mixed));
        assert_eq!(mixed["properties"]["mode"]["enum"], json!(["fast", "slow"]));
        assert_eq!(mixed["properties"]["embedded"], embedded_before);
    }

    #[test]
    fn skips_sibling_merge_under_draft06_and_draft07() {
        for dialect in [
            "http://json-schema.org/draft-06/schema#",
            "http://json-schema.org/draft-07/schema#",
        ] {
            let mut schema = json!({
                "$schema": dialect,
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
                    "mode": {"$ref": "#/$defs/Mode", "const": "safe"},
                    "documented": {"$ref": "#/$defs/Mode", "description": "ignored"},
                    "bare": {"$ref": "#/$defs/Mode"}
                }
            });
            assert!(collapse_const_unions(&mut schema), "dialect {dialect}");
            for prop in ["mode", "documented"] {
                let node = &schema["properties"][prop];
                assert_eq!(node["$ref"], "#/$defs/Mode");
                assert!(node.get("enum").is_none());
            }
            assert_eq!(
                schema["properties"]["bare"]["enum"],
                json!(["safe", "fast"])
            );
            assert!(schema["$defs"]["Mode"].is_object());
        }
    }

    #[test]
    fn reports_change_when_pruning_unused_defs_and_skips_plain_schema() {
        let mut with_unused = json!({
            "type": "object",
            "$defs": {
                "Unused": {"type": "string", "enum": ["a"]},
                "Kept": {"type": "object", "properties": {"x": {"type": "number"}}}
            },
            "properties": {"kept": {"$ref": "#/$defs/Kept"}}
        });
        assert!(collapse_const_unions(&mut with_unused));
        assert!(with_unused["$defs"].get("Unused").is_none());
        assert!(with_unused["$defs"]["Kept"].is_object());

        let mut plain = json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"]
        });
        let before = plain.clone();
        assert!(!collapse_const_unions(&mut plain));
        assert_eq!(plain, before);

        let mut non_object = json!("not-an-object");
        assert!(!normalize_input_schema(&mut non_object));
    }
