use super::*;

#[test]
fn single_prompt_preserves_defaults_without_submitting_them() -> Result {
    let prompts = normalize_questions(
        &json!({"question":"Pick","options":[{"label":"Blue","value":" b "}],
        "initialAnswer":" b ","allowCustomAnswer":false}),
    )?;
    assert_eq!(prompts[0]["initialAnswer"], " b ");
    assert_eq!(prompts[0]["options"][0]["value"], " b ");
    assert!(answers(&prompts, &json!({})).is_err());
    assert!(answers(&prompts, &json!({"q0":"Blue"})).is_err());
    assert!(answers(&prompts, &json!({"q0":"b"})).is_err());
    assert!(answers(&prompts, &json!({"q0":[" b "," b "]})).is_err());
    let reply = answers(&prompts, &json!({"q0":" b "}))?;
    assert_eq!(reply.fields["q0"], " b ");
    assert_eq!(reply.ordered[0], [" b "]);
    Ok(())
}

#[test]
fn multi_and_free_text_defaults_preserve_order_and_whitespace() -> Result {
    let prompts = normalize_questions(&json!([
        {"questionId":"choices","prompt":"Pick","multiple":true,"custom":false,
         "options":["One",{"label":"Two","value":"2"}],"initialAnswers":["2","One"]},
        {"name":"body","title":"Edit","defaultValue":"  body\n","allowCustomAnswer":true},
        {"question":"Extra","required":false}
    ]))?;
    assert_eq!(prompts[0]["initialAnswers"], json!(["2", "One"]));
    assert_eq!(prompts[0]["allowCustomAnswer"], false);
    assert_eq!(prompts[1]["initialAnswer"], "  body\n");
    let reply = answers(
        &prompts,
        &json!({"body":"  updated\n","choices":["One","2"]}),
    )?;
    assert_eq!(reply.ordered[0], ["One", "2"]);
    assert_eq!(
        reply.fields,
        json!({"choices":["One","2"],"body":"  updated\n","q2":null})
    );
    Ok(())
}

#[test]
fn unsafe_or_malformed_prompts_do_not_become_open_questions() {
    for raw in [
        json!({"title":"Token","secret":true,"initialAnswer":"hidden"}),
        json!([{"question":"Pick","initialAnswers":["a",1]}]),
        json!([{"question":"Pick","allowCustomAnswer":"false"}]),
        json!([{"question":"Pick","options":[{"label":"Yes","value":true}]}]),
        json!([{"question":"First","id":"same"},{"question":"Second","id":"same"}]),
    ] {
        assert!(normalize_questions(&raw).is_err());
    }
}

#[test]
fn native_aliases_keep_choice_metadata_and_wire_answers() -> Result {
    for multi in ["multiSelect", "multiple", "allowMultiple"] {
        for custom in ["allowCustomAnswer", "custom", "isOther", "allowOther"] {
            let raw = json!({"id":"q","header":"  ","question":"Which?",multi:true,custom:true,
                "minSelections":1,"maxSelections":3,"allowCustomAnswerWithOptions":true,
                "options":[{"label":"  Yes ", "description":null},{"label":"Other","isOther":true}]});
            let normalized = normalize_questions(&raw)?;
            let q = &normalized[0];
            assert_eq!(q["header"], "Which?");
            assert_eq!(q["multiSelect"], true);
            assert_eq!(q["allowCustomAnswer"], true);
            assert_eq!(q["allowCustomAnswerWithOptions"], true);
            assert_eq!(q["minSelections"], 1);
            assert_eq!(q["maxSelections"], 3);
            assert_eq!(q["options"][0], json!({"label":"Yes","description":""}));
            assert_eq!(q["options"][1]["isOther"], true);
            let reply = answers(&normalized, &json!({"q":["Yes","custom"]}))?;
            assert_eq!(reply.ordered[0], ["Yes", "custom"]);
        }
    }
    let free = normalize_questions(&json!({"question":"Text","isOther":false,"options":[]}))?;
    assert_eq!(free[0]["allowCustomAnswer"], true);
    Ok(())
}

#[test]
fn malformed_choice_constraints_cannot_create_a_waiting_request() {
    for raw in [
        json!({"question":"A","options":[{"label":" "}]}),
        json!({"question":"B","options":[{"label":"B","isOther":42}]}),
        json!({"question":"C","allowCustomAnswerWithOptions":"false"}),
        json!({"question":"D","maxSelections":-1}),
        json!({"question":"E","minSelections":2,"multiple":true,"maxSelections":1}),
        json!({"question":"F","minSelections":2}),
    ] {
        assert!(normalize_questions(&raw).is_err());
    }
}
