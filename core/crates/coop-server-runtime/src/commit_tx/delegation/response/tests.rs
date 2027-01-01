use super::*;
use serde_json::json;

fn check(mut question: Value, answer: Value) -> Result<Value> {
    question["id"] = json!("q");
    let mut answers = json!({"q":answer});
    validate_answers(
        &json!({"questions":[question]}),
        &mut answers,
        &Fields::new(),
    )?;
    Ok(answers["q"].take())
}

#[test]
fn cardinality_and_wire_values_apply_to_all_questions() -> Result {
    for open in [true, false] {
        let mut q = json!({"allowCustomAnswer":open,"options":[{"label":"Red","value":" r "},{"label":"Blue"}]});
        for invalid in [
            json!([" r ", "Blue"]),
            json!(" "),
            json!([]),
            json!([1]),
            json!({"answers":["\t"]}),
            json!(null),
            json!({"answer":"Blue"}),
        ] {
            assert!(check(q.clone(), invalid).is_err());
        }
        assert_eq!(
            check(q.clone(), json!({"answers":[" r "]}))?,
            json!([" r "])
        );
        assert_eq!(check(q.clone(), json!("Blue"))?, "Blue");
        assert_eq!(check(q.clone(), json!("Red")).is_ok(), open);
        q["multiSelect"] = json!(true);
        assert!(check(q.clone(), json!(["Blue", "Blue"])).is_err());
        assert!(check(q.clone(), json!(["Blue", "  "])).is_err());
        q["required"] = json!(false);
        assert_eq!(check(q, json!([]))?, json!([]));
    }
    Ok(())
}

#[test]
fn a_custom_value_counts_unless_it_replaces_or_supplements_a_bounded_field() -> Result {
    let mut q = json!({"multiSelect":true,"minSelections":2,"maxSelections":2,
        "options":[{"label":"A"},{"label":"B"},{"label":"C"}]});
    assert!(check(q.clone(), json!(["A"])).is_err());
    assert_eq!(
        check(q.clone(), json!(["A", "text"]))?,
        json!(["A", "text"])
    );
    assert!(check(q.clone(), json!(["A", "B", "text"])).is_err());
    q["allowCustomAnswerWithOptions"] = json!(false);
    assert!(check(q.clone(), json!(["A", "text"])).is_err());
    assert!(check(q.clone(), json!(["text", "free"])).is_err());
    assert!(check(q.clone(), json!(["A"])).is_err());
    assert!(check(q.clone(), json!(["A", "B", "C"])).is_err());
    assert_eq!(check(q.clone(), json!("text"))?, "text");
    assert_eq!(check(q.clone(), json!(["B", "A"]))?, json!(["B", "A"]));
    q["allowCustomAnswer"] = json!(false);
    assert!(check(q, json!("text")).is_err());
    Ok(())
}

#[test]
fn paired_companion_does_not_inflate_the_main_selection() -> Result {
    let mut q = json!({"pairedOptions":true,"requireOption":true,"multiSelect":true,
        "minSelections":1,"maxSelections":1,"options":[{"label":"A"},{"label":"B"}]});
    assert!(check(q.clone(), json!(["text"])).is_err());
    assert!(check(q.clone(), json!(["A", "B"])).is_err());
    assert!(check(q.clone(), json!(["A", "text", "more"])).is_err());
    assert_eq!(
        check(q.clone(), json!(["A", "text"]))?,
        json!(["A", "text"])
    );
    q["requireOption"] = json!(false);
    q["options"][1]["isOther"] = json!(true);
    assert_eq!(check(q.clone(), json!("text"))?, "text");
    q["maxSelections"] = json!(2);
    q["minSelections"] = json!(2);
    assert!(check(q.clone(), json!("text")).is_err());
    q["required"] = json!(false);
    assert_eq!(check(q, json!("text"))?, "text");
    Ok(())
}

#[test]
fn open_placeholders_are_text_unless_they_have_a_preview() -> Result {
    let mut q = json!({"multiSelect":true,"allowCustomAnswerWithOptions":false,
        "minSelections":2,"options":[{"label":"A"},{"label":"Other","isOther":true,"preview":" "}]});
    assert_eq!(check(q.clone(), json!("Other"))?, "Other");
    assert!(check(q.clone(), json!(["A", "Other"])).is_err());
    q["options"][1]["preview"] = json!("files");
    assert!(check(q.clone(), json!("Other")).is_err());
    assert_eq!(
        check(q.clone(), json!(["A", "Other"]))?,
        json!(["A", "Other"])
    );
    q["options"][1]["preview"] = json!("");
    q["allowCustomAnswer"] = json!(false);
    assert_eq!(check(q, json!(["A", "Other"]))?, json!(["A", "Other"]));
    Ok(())
}

#[test]
fn free_text_constraints_validate_each_custom_value_only() -> Result {
    let mut q = json!({"multiSelect":true,"customPattern":"^文.+$","maxCustomLength":2,
        "options":[{"label":"preset"}]});
    assert_eq!(
        check(q.clone(), json!(["preset", "文🙂"]))?,
        json!(["preset", "文🙂"])
    );
    assert!(check(q.clone(), json!(["文字", "ab"])).is_err());
    assert!(check(q.clone(), json!("文字文")).is_err());
    q["customPattern"] = json!("(");
    assert!(check(q, json!("文字")).is_err());
    Ok(())
}

#[test]
fn scalar_and_branch_constraints_must_both_match_before_resolution() -> Result {
    let q = json!({"customPattern":"^a","additionalPattern":"z$","minCustomLength":3,"maxCustomLength":3});
    assert_eq!(check(q.clone(), json!("a🙂z"))?, "a🙂z");
    for text in ["az", "a🙂🙂z", "axx", "xxz"] {
        assert!(check(q.clone(), json!(text)).is_err());
    }
    let mut numeric = json!({"customType":"integer","minimum":-1,"maximum":2});
    for text in ["-2", "3", "1.2", "NaN", "1+1"] {
        assert!(check(numeric.clone(), json!(text)).is_err());
    }
    assert_eq!(check(numeric.clone(), json!("-1"))?, "-1");
    assert_eq!(check(numeric.clone(), json!("2"))?, "2");
    numeric["customType"] = json!("number");
    assert_eq!(check(numeric, json!("1.2"))?, "1.2");
    Ok(())
}

#[test]
fn attachment_references_are_private_and_validate_as_custom_text() -> Result {
    let mut item = json!({"questions":[{"id":"q","options":[{"label":"A"}]}]});
    let mut fields = Fields::new();
    fields.insert(
        "attachmentsByQuestionId".into(),
        json!({"q":[{"name":"image.png"}]}),
    );
    let mut answers = json!({"q":[]});
    assert!(validate_answers(&item, &mut answers, &fields).is_err());
    fields.insert(
        "questionAttachmentReferences".into(),
        json!({"q":"image-path"}),
    );
    let private = validate_answers(&item, &mut answers, &fields)?;
    assert_eq!(private, Some(json!({"q":["image-path"]})));
    assert_eq!(answers, json!({"q":[]}));
    item["questions"][0]["allowCustomAnswer"] = json!(false);
    assert!(validate_answers(&item, &mut answers, &fields).is_err());
    item["questions"][0]["allowCustomAnswer"] = json!(true);
    for value in [json!(" "), json!(["A"]), json!(["one", "two"])] {
        assert!(validate_answers(&item, &mut json!({"q":value}), &fields).is_err());
    }
    item["questions"][0]["multiSelect"] = json!(true);
    item["questions"][0]["maxSelections"] = json!(2);
    let mut both = json!({"q":["A","notes"]});
    let private = validate_answers(&item, &mut both, &fields)?;
    assert_eq!(private, Some(json!({"q":["A","notes\nimage-path"]})));
    assert_eq!(both, json!({"q":["A","notes"]}));
    item["questions"][0]["maxCustomLength"] = json!(5);
    assert!(validate_answers(&item, &mut both, &fields).is_err());
    Ok(())
}

#[test]
fn undeclared_questions_cannot_be_forwarded_to_the_provider() -> Result {
    let item = json!({"questions":[{"id":"q","required":false}]});
    assert!(validate_answers(&item, &mut json!({"unknown":"reply"}), &Fields::new()).is_err());
    assert!(validate_answers(&item, &mut json!({}), &Fields::new())?.is_none());
    Ok(())
}
