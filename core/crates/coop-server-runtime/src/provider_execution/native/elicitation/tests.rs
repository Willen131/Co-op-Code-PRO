use super::*;

#[test]
fn flat_form_preserves_defaults_titles_and_types_without_inventing_optional_answers() -> Result {
    let params = json!({"message":"Configure the task","requestedSchema":{"type":"object",
        "required":["team","tags","ready","count","cost"],
        "properties":{
            "team":{"type":"string","oneOf":[{"const":"ops","title":"Operations"}],"default":"ops"},
            "tags":{"type":"array","items":{"anyOf":[{"const":"r","title":"Red"},{"const":"b","title":"Blue"}]},"default":["b"]},
            "ready":{"type":"boolean","default":false},
            "count":{"type":"integer","minimum":1,"default":2},
            "cost":{"type":"number","maximum":20.5,"default":0.25},
            "note":{"type":"string","default":"optional"}
        }
    }});
    let questions = form_questions(&params).ok_or("missing form")?;
    let field = |id: &str| {
        questions
            .as_array()
            .and_then(|qs| qs.iter().find(|q| q["id"] == id))
            .ok_or("no question")
    };
    assert!(
        questions[0]["question"]
            .as_str()
            .is_some_and(|s| s.contains("Configure the task"))
    );
    assert_eq!(field("team")?["options"][0]["value"], "ops");
    assert_eq!(field("team")?["options"][0]["label"], "Operations");
    assert_eq!(field("team")?["allowCustomAnswer"], false);
    assert_eq!(field("tags")?["initialAnswers"], json!(["b"]));
    assert_eq!(field("ready")?["initialAnswer"], "false");
    assert_eq!(field("count")?["initialAnswer"], "2");
    assert_eq!(field("cost")?["initialAnswer"], "0.25");
    assert_eq!(field("note")?["required"], false);
    let fields = json!({"team":"ops","tags":["r","b"],"ready":"false","count":"5","cost":"1.25","note":null,"extra":"x"});
    assert_eq!(
        content(&params, &questions, &fields),
        Some(json!({"team":"ops","tags":["r","b"],"ready":false,"count":5,"cost":1.25}))
    );
    for (key, bad) in [
        ("count", json!("0")),
        ("count", json!("3.5")),
        ("cost", json!("NaN")),
        ("cost", json!("21")),
        ("ready", json!("yes")),
        ("team", json!("Operations")),
        ("tags", json!(["r", "r"])),
        ("tags", json!(["x"])),
        ("team", Value::Null),
    ] {
        let mut invalid = fields.clone();
        invalid[key] = bad;
        assert!(content(&params, &questions, &invalid).is_none());
    }
    Ok(())
}

#[test]
fn invalid_schemas_and_sensitive_fields_are_never_projected() {
    let mut params = json!({"mode":"form","requestedSchema":{"type":"object","properties":{}}});
    assert!(form_questions(&params).is_none());
    for spec in [
        json!({"type":"object"}),
        json!({"type":"string","format":"password"}),
        json!({"type":"string","writeOnly":true}),
        json!({"type":"boolean","default":"false"}),
        json!({"type":"array","items":{"type":"object"}}),
        json!({"type":"array","items":{"type":"string","enum":["x"]},"default":["y"]}),
        json!({"type":"string","enum":["x","x"]}),
        json!({"type":"string","enum":["a","b"],"enumNames":["X","X"]}),
        json!({"type":"integer","enum":[1,2.5]}),
        json!({"type":"string","anyOf":[{"const":"x"}]}),
        json!({"type":"string","enum":["x"],"default":"y"}),
    ] {
        params["requestedSchema"]["properties"]["key"] = spec;
        assert!(form_questions(&params).is_none());
    }
    params["requestedSchema"]["properties"]["key"] =
        json!({"type":"string","enum":["x"],"enumNames":["Display"]});
    assert!(form_questions(&params).is_some());
    params["mode"] = json!("url");
    assert!(form_questions(&params).is_none());
    params["mode"] = json!("form");
    params["requestedSchema"]["required"] = json!(["missing"]);
    assert!(form_questions(&params).is_none());
}

#[test]
fn unlabelled_scalar_enums_and_typed_constants_roundtrip_without_coercion() -> Result {
    let params = json!({"requestedSchema":{"type":"object","properties":{
        "count":{"type":"integer","enum":[1,2],"default":2},
        "enabled":{"type":"boolean","enum":[true,false]},
        "speed":{"oneOf":[{"const":0.5,"title":"Half"},{"const":1,"title":"Full"}]}
    }}});
    let questions = form_questions(&params).ok_or("missing enum fields")?;
    let count = questions
        .as_array()
        .and_then(|qs| qs.iter().find(|q| q["id"] == "count"))
        .ok_or("missing count")?;
    assert_eq!(count["initialAnswer"], "2");
    assert_eq!(count["options"][0]["label"], "1");
    let mut fields = json!({"count":"1","enabled":"false","speed":"0.5"});
    assert_eq!(
        content(&params, &questions, &fields),
        Some(json!({"count":1,"enabled":false,"speed":0.5}))
    );
    fields["speed"] = json!("Half");
    assert!(content(&params, &questions, &fields).is_none());
    Ok(())
}

#[test]
fn strings_and_array_items_accept_titled_alternatives_in_either_order() -> Result {
    for tag in ["oneOf", "anyOf", "enum"] {
        let entries = json!([
            {"const":" ca ","title":"Canada","description":"North"},
            {"value":"mx","title":"Mexico"}
        ]);
        let mut field = json!({"type":"string"});
        field[tag] = entries;
        for multi in [false, true] {
            let mut spec = if multi {
                json!({"type":"array","items":field,"minItems":1,"maxItems":1})
            } else {
                field.clone()
            };
            let value = if multi {
                json!([" ca "])
            } else {
                json!(" ca ")
            };
            spec["default"] = value.clone();
            let params = json!({"requestedSchema":{"type":"object","properties":{"region":spec}}});
            let questions = form_questions(&params).ok_or("missing alternative")?;
            let question = &questions[0];
            assert_eq!(question["allowCustomAnswer"], false);
            assert_eq!(
                question["options"][0],
                json!({"label":"Canada","value":" ca ","description":"North"})
            );
            assert_eq!(question["options"][1]["value"], "mx");
            let initial = if multi {
                "initialAnswers"
            } else {
                "initialAnswer"
            };
            assert_eq!(question[initial], value);
            assert_eq!(
                content(&params, &questions, &json!({"region":value})),
                Some(json!({"region":value}))
            );
            let label = if multi {
                json!(["Canada"])
            } else {
                json!("Canada")
            };
            assert!(content(&params, &questions, &json!({"region":label})).is_none());
            assert!(content(&params, &questions, &json!({"region":[" ca ","mx"]})).is_none());
        }
    }
    Ok(())
}

#[test]
fn titled_scalar_and_array_choices_recover_exact_json_values() -> Result {
    let params = json!({"requestedSchema":{"type":"object","properties":{
        "large":{"type":"integer","oneOf":[{"const":9007199254740993_u64,"title":"Large"}],"default":9007199254740993_u64},
        "cost":{"type":"number","enum":[{"value":0.25,"title":"Quarter"}]},
        "enabled":{"type":"boolean","anyOf":[{"value":false,"title":"Disabled"}],"default":false},
        "levels":{"type":"array","items":{"type":"integer","enum":[1,2],"enumNames":["Low","High"]},"default":[2,1]}
    }}});
    let questions = form_questions(&params).ok_or("missing typed form")?;
    let fields =
        json!({"large":"9007199254740993","cost":"0.25","enabled":"false","levels":["2","1"]});
    for q in questions.as_array().ok_or("missing questions")? {
        assert_eq!(q["allowCustomAnswer"], false);
        let id = q["id"].as_str().ok_or("missing field")?;
        if id == "levels" {
            assert_eq!(q["initialAnswers"], fields[id]);
        } else if id != "cost" {
            assert_eq!(q["initialAnswer"], fields[id]);
        }
    }
    assert_eq!(
        content(&params, &questions, &fields),
        Some(json!({
            "large":9007199254740993_u64,"cost":0.25,"enabled":false,"levels":[2,1]
        }))
    );
    for bad in [
        json!({"large":"9007199254740992"}),
        json!({"cost":"0.250"}),
        json!({"enabled":"true"}),
        json!({"levels":["1","1"]}),
        json!({"levels":["Low"]}),
    ] {
        assert!(content(&params, &questions, &bad).is_none());
    }
    Ok(())
}

#[test]
fn ambiguous_sensitive_and_out_of_bounds_alternatives_are_declined() {
    for spec in [
        json!({"type":"string","oneOf":[{"const":"x","value":"y","title":"A"}]}),
        json!({"type":"string","enum":["a"],"anyOf":[{"const":"x","title":"X"}]}),
        json!({"type":"string","oneOf":[{"value":"a","title":"X","sensitive":true}]}),
        json!({"type":"string","anyOf":[{"value":"a","title":" "}]}),
        json!({"type":"integer","oneOf":[{"const":1.5,"title":"Bad"}]}),
        json!({"type":"integer","enum":[{"value":1,"title":"One"}],"default":"1"}),
        json!({"type":"number","minimum":2,"enum":[{"value":1,"title":"One"}]}),
        json!({"type":"array","items":{"type":"string","oneOf":[{"const":1,"title":"One"}]}}),
        json!({"type":"array","items":{"oneOf":[{"const":1,"title":"One"},{"const":"1","title":"Other"}]}}),
        json!({"type":"array","items":{"type":"integer","enum":[1,2],"enumNames":["A","B"]},"minItems":3}),
        json!({"type":"array","items":{"anyOf":[{"value":"x","title":"X","writeOnly":true}]}}),
        json!({"type":"string","enum":(0..129).map(|i|i.to_string()).collect::<Vec<_>>()}),
    ] {
        let params = json!({"requestedSchema":{"type":"object","properties":{"key":spec}}});
        assert!(form_questions(&params).is_none(), "{spec}");
    }
}

#[test]
fn companion_fields_are_bound_by_semantics_even_when_sorted_before_main() -> Result {
    for key in [
        "other", "custom", "q1_other", "q1Other", "other_q1", "details",
    ] {
        let mut params = json!({"message":"Choose", "url":null,
            "requestedSchema":{"type":"object","required":["q1"],"properties":{
                "q1":{"type":"string","title":"Region","enum":["US","CA","Other"],"default":"US"}
            }}
        });
        let mut extra = json!({"type":"string","pattern":"^[A-Z]+$","maxLength":2,"default":"MX"});
        if key == "details" {
            extra["description"] = json!("Optional free-form answer to: Region");
        }
        params["requestedSchema"]["properties"][key] = extra;
        let questions = form_questions(&params).ok_or("missing pair")?;
        let public = questions::normalize_questions(&questions)?;
        assert_eq!(public.len(), 1);
        let q = &public[0];
        assert_eq!(q["id"], "q1");
        assert!(
            q["question"]
                .as_str()
                .is_some_and(|s| s.starts_with("Choose"))
        );
        assert_eq!(q["multiSelect"], true);
        assert_eq!(q["maxSelections"], 1);
        assert_eq!(q["pairedOptions"], true);
        assert_eq!(q["allowCustomAnswer"], true);
        assert_eq!(q["allowCustomAnswerWithOptions"], true);
        assert_eq!(q["options"][2]["isOther"], true);
        assert_eq!(q["requireOption"], false);
        assert_eq!(q["initialAnswers"], json!(["US", "MX"]));
        assert_eq!(q["customPattern"], "^[A-Z]+$");
        assert_eq!(q["maxCustomLength"], 2);
        assert!(q.get("pairedField").is_none());
        for (items, expected) in [
            (json!(["MX"]), json!({"q1":"Other",(key):"MX"})),
            (json!(["MX", "US"]), json!({"q1":"US",(key):"MX"})),
            (json!(["CA"]), json!({"q1":"CA"})),
        ] {
            assert_eq!(
                content(&params, &questions, &json!({"q1":items})),
                Some(expected)
            );
        }
        for items in [
            json!(["UK", "MX"]),
            json!(["US", "CA"]),
            json!(["us"]),
            json!(["XYZ"]),
            json!([]),
        ] {
            assert!(content(&params, &questions, &json!({"q1":items})).is_none());
        }
    }
    Ok(())
}

#[test]
fn required_enum_without_other_stays_required_and_ambiguous_notes_stay_visible() -> Result {
    let mut params = json!({"requestedSchema":{"type":"object","required":["q1"],"properties":{
        "q1":{"type":"array","items":{"type":"integer","enum":[1,2]},"minItems":1,"maxItems":2},
        "other_q1":{"type":"string"},
        "second":{"type":"string","enum":["x"]},
        "other":{"type":"string"}
    }}});
    let questions = form_questions(&params).ok_or("missing form")?;
    let list = questions.as_array().ok_or("missing questions")?;
    assert_eq!(list.len(), 3);
    let main = list
        .iter()
        .find(|q| q["id"] == "q1")
        .ok_or("missing main")?;
    assert_eq!(main["requireOption"], true);
    assert!(content(&params, &questions, &json!({"q1":["new"]})).is_none());
    assert_eq!(
        content(
            &params,
            &questions,
            &json!({"q1":["2","new","1"],"other":"independent"})
        ),
        Some(json!({"q1":[2,1],"other_q1":"new","other":"independent"}))
    );
    params["requestedSchema"]["required"] = json!([]);
    let optional = form_questions(&params).ok_or("missing optional form")?;
    assert_eq!(
        content(&params, &optional, &json!({"q1":["new"]})),
        Some(json!({"other_q1":"new"}))
    );
    params["requestedSchema"]["properties"]["q1Other"] = json!({"type":"string"});
    let ambiguous = form_questions(&params).ok_or("missing ambiguous form")?;
    assert_eq!(ambiguous.as_array().map(Vec::len), Some(5));
    Ok(())
}

#[test]
fn open_array_and_mixed_enums_preserve_types_patterns_and_counts() -> Result {
    for kind in ["anyOf", "oneOf"] {
        let params = json!({"requestedSchema":{"type":"object","properties":{
            "authors":{"type":"array","items":{"type":"string","pattern":"^[A-Z][a-z]+$"},
                "minItems":2,"maxItems":3,"default":["Joe","Kim"]},
            "tags":{"type":"array","items":{(kind):[
                {"type":"string","pattern":"^[a-z]+$"},
                {"enum":["A","B"],"enumNames":["Alpha","Beta"]},
                {"const":5,"title":"Five"}
            ]}}
        }}});
        let questions = form_questions(&params).ok_or("missing form")?;
        let public = questions::normalize_questions(&questions)?;
        assert_eq!(public.len(), 2);
        let authors = public
            .iter()
            .find(|q| q["id"] == "authors")
            .ok_or("no authors")?;
        assert_eq!(authors["minSelections"], 2);
        assert_eq!(authors["maxSelections"], 3);
        assert_eq!(authors["customPattern"], "^[A-Z][a-z]+$");
        assert_eq!(authors["allowCustomAnswer"], true);
        assert_eq!(authors["initialAnswers"], json!(["Joe", "Kim"]));
        let tags = public.iter().find(|q| q["id"] == "tags").ok_or("no tags")?;
        assert_eq!(tags["allowCustomAnswer"], true);
        assert_eq!(tags["options"][1]["label"], "Beta");
        assert_eq!(tags["options"][2]["value"], "5");
        let fields = json!({"authors":["Jo","Al"],"tags":["A","5","custom"]});
        assert_eq!(
            content(&params, &questions, &fields),
            Some(json!({"authors":["Jo","Al"],"tags":["A",5,"custom"]}))
        );
        for invalid in [
            json!({"authors":["Jo"]}),
            json!({"authors":["Jo","!"]}),
            json!({"authors":["Jo","Al","Bob","Ed"]}),
            json!({"tags":["Z"]}),
        ] {
            assert!(content(&params, &questions, &invalid).is_none());
        }
    }
    Ok(())
}

#[test]
fn unsafe_and_unrenderable_branches_remain_closed() {
    for spec in [
        json!({"type":"string","pattern":"["}),
        json!({"type":"string","oneOf":[{"enum":["a"]},{"type":"string","format":"password"}]}),
        json!({"type":"string","anyOf":[{"enum":["b"],"writeOnly":true},{"type":"string"}]}),
        json!({"type":"array","items":{"type":"string","secret":true}}),
        json!({"type":"array","items":{"type":"string"},"minItems":3,"maxItems":2}),
    ] {
        let params = json!({"requestedSchema":{"type":"object","properties":{"field":spec}}});
        assert!(form_questions(&params).is_none());
    }
    let unsafe_url = json!({"mode":"form","url":"https://invalid.test","requestedSchema":{"type":"object","properties":{"q":{"type":"string"}}}});
    assert!(!is_form(&unsafe_url));
    assert!(form_questions(&unsafe_url).is_none());
}

#[test]
fn typing_the_hidden_placeholder_literally_keeps_the_companion_text() -> Result {
    let params = json!({"requestedSchema":{"type":"object","required":["color"],"properties":{
        "color":{"type":"string","enum":["Red","Other"],"default":"Other"},
        "other":{"type":"string","default":"Green"}
    }}});
    let questions = form_questions(&params).ok_or("missing color")?;
    assert_eq!(questions[0]["initialAnswers"], json!(["Green"]));
    for (submitted, expected) in [
        (
            json!(["Red", "Other"]),
            json!({"color":"Red","other":"Other"}),
        ),
        (json!(["Other"]), json!({"color":"Other","other":"Other"})),
    ] {
        assert_eq!(
            content(&params, &questions, &json!({"color":submitted})),
            Some(expected)
        );
    }
    Ok(())
}

#[test]
fn localized_placeholder_recovers_the_original_scalar_instead_of_the_title() -> Result {
    let params = json!({"requestedSchema":{"type":"object","required":["q"],"properties":{
        "q":{"type":"integer","enum":[1,2],"enumNames":["首选","其他（请补充）"]},
        "other":{"type":"string"}
    }}});
    let questions = form_questions(&params).ok_or("no localized question")?;
    assert_eq!(questions[0]["options"][1]["isOther"], true);
    assert_eq!(
        content(&params, &questions, &json!({"q":["绿色"]})),
        Some(json!({"q":2,"other":"绿色"}))
    );
    Ok(())
}

#[test]
fn projected_number_constraints_use_the_same_decoder_at_commit_and_reply() -> Result {
    for kind in ["integer", "number"] {
        let params = json!({"requestedSchema":{"type":"object","properties":{
            "count":{"type":kind,"minimum":-1,"maximum":3}
        }}});
        let questions = form_questions(&params).ok_or("missing number")?;
        let q = &questions[0];
        assert_eq!(q["customType"], kind);
        assert_eq!(q["minimum"], -1);
        assert_eq!(q["maximum"], 3);
        for (text, expected) in [
            ("-1", true),
            ("3", true),
            ("1.5", kind == "number"),
            ("4", false),
            ("-2", false),
            ("abc", false),
            ("NaN", false),
        ] {
            assert_eq!(valid_number(q, text), expected);
            assert_eq!(
                content(&params, &questions, &json!({"count":text})).is_some(),
                expected
            );
        }
    }
    let q = render_field("count", &json!({"type":"integer","enum":[1,2]}), true)?;
    assert!(q.get("customType").is_none());
    assert!(valid_number(&q, "text"));
    Ok(())
}

#[test]
fn mixed_custom_array_projects_intersection_and_both_patterns() -> Result {
    let params = json!({"requestedSchema":{"type":"object","properties":{
        "tags":{"type":"array","items":{"type":"string","minLength":2,"maxLength":4,
            "pattern":"^A", "anyOf":[{"const":"AB","title":"Alpha"},
            {"type":"string","minLength":3,"maxLength":6,"pattern":"C$"}]}},
        "authors":{"type":"array","items":{"type":"string"}}
    }}});
    let questions = form_questions(&params).ok_or("missing mixed form")?;
    let list = questions.as_array().ok_or("missing questions")?;
    assert_eq!(list.len(), 2);
    for q in list {
        assert_eq!(q["customValuesByLine"], true);
    }
    let tags = list
        .iter()
        .find(|q| q["id"] == "tags")
        .ok_or("missing tags")?;
    assert_eq!(tags["minCustomLength"], 3);
    assert_eq!(tags["maxCustomLength"], 4);
    assert_eq!(tags["customPattern"], "C$");
    assert_eq!(tags["additionalPattern"], "^A");
    assert_eq!(
        content(&params, &questions, &json!({"tags":["AB","ABC"]})),
        Some(json!({"tags":["AB","ABC"]}))
    );
    for value in ["AC", "AZZZC", "XBC", "ABD"] {
        assert!(content(&params, &questions, &json!({"tags":[value]})).is_none());
    }
    Ok(())
}

#[test]
fn paired_fields_keep_text_constraints_without_splitting_lines() -> Result {
    let params = json!({"requestedSchema":{"type":"object","properties":{
        "q":{"type":"array","items":{"enum":["A","B"]}},
        "other":{"type":"string","minLength":3,"maxLength":10,"pattern":"^A"}
    }}});
    let questions = form_questions(&params).ok_or("missing paired form")?;
    let q = &questions[0];
    assert_eq!(q["minCustomLength"], 3);
    assert_eq!(q["maxCustomLength"], 10);
    assert_eq!(q["customPattern"], "^A");
    assert!(q.get("customValuesByLine").is_none());
    assert_eq!(
        content(&params, &questions, &json!({"q":["B","A\nmore"]})),
        Some(json!({"q":["B"],"other":"A\nmore"}))
    );
    Ok(())
}

#[test]
fn malformed_or_contradictory_bounds_do_not_open_a_prompt() {
    for field in [
        json!({"type":"number","minimum":"2"}),
        json!({"type":"integer","maximum":null}),
        json!({"type":"number","minimum":10,"maximum":1}),
        json!({"type":"string","minLength":-1}),
        json!({"type":"string","maxLength":1.5}),
        json!({"type":"string","minLength":3,"anyOf":[{"type":"string","maxLength":2}]}),
    ] {
        assert!(render_field("q", &field, true).is_err());
    }
}
