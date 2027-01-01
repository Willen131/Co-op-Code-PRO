use super::*;

fn fields(form: &Value) -> Option<(&Value, &[Value])> {
    let raw = form
        .get("fields")
        .or_else(|| form.get("questions"))
        .or_else(|| form.get("field"))
        .or_else(|| form.get("question").filter(|q| q.is_object()))
        .or_else(|| {
            (form.is_string()
                || ["question", "prompt", "text", "key"]
                    .iter()
                    .any(|key| form[*key].is_string()))
            .then_some(form)
        })?;
    let items = match raw {
        Value::Array(items) => items.as_slice(),
        Value::String(_) | Value::Object(_) => std::slice::from_ref(raw),
        _ => return None,
    };
    ((1..=64).contains(&items.len()) && !items.iter().any(unsupported)).then_some((raw, items))
}

pub(super) async fn ask(job: &Job, state: &mut Turn<'_>, form: &Value) -> Result<Option<Value>> {
    if unsupported(form) || form.get("mode").is_some_and(|m| m != "form") {
        return Ok(None);
    }
    if let Some(schema) = form
        .get("requestedSchema")
        .or_else(|| form.get("schema"))
        .or_else(|| (form["type"] == "object" && form["properties"].is_object()).then_some(form))
    {
        let params = json!({
            "requestedSchema": schema,
            "message": form.get("message").unwrap_or(&form["title"])
        });
        let Some(typed) = elicitation::form_questions(&params) else {
            return Ok(None);
        };
        let Some(answers) = collect(job, state, &typed).await? else {
            return Ok(None);
        };
        return Ok(elicitation::content(&params, &typed, &answers.fields));
    }
    let Some((raw, fields)) = fields(form) else {
        return Ok(None);
    };
    // Legacy form.asked events supply ready-made questions.
    if fields
        .iter()
        .all(|f| matches!(f["type"].as_str(), None | Some("text" | "select")))
    {
        if fields
            .iter()
            .any(|field| questions::prompt(field).is_none())
        {
            return Ok(None);
        }
        return ask_questions(job, state, raw).await;
    }
    // OpenCode allows custom values alongside suggestions. JSON Schema enums
    // are closed, so use the question path for these native choice forms.
    if fields.iter().all(is_choice) {
        let Some(questions) = native_questions(form, fields) else {
            return Ok(None);
        };
        return ask_questions(job, state, &questions).await;
    }
    let Some((mut params, custom)) = mixed_params(form, fields) else {
        return Ok(None);
    };
    // Render the title only on the first visible field, after restoring native order.
    let title = params["message"].take();
    let Some(typed) = elicitation::form_questions(&params) else {
        return Ok(None);
    };
    let Some(prompts) = merged_prompts(fields, &typed, custom.as_ref(), &title) else {
        return Ok(None);
    };
    let Some(answers) = collect(job, state, &prompts).await? else {
        return Ok(None);
    };
    Ok(mixed_content(
        &params,
        &typed,
        custom.as_ref(),
        &answers.fields,
    ))
}

fn merged_prompts(
    fields: &[Value],
    typed: &Value,
    custom: Option<&Value>,
    title: &Value,
) -> Option<Value> {
    let mut prompts = typed.as_array()?.clone();
    if let Some(custom) = custom {
        prompts.extend_from_slice(custom.as_array()?);
    }
    prompts.sort_by_key(|q| fields.iter().position(|f| field_key(f) == q["id"].as_str()));
    if let Some(title) = title.as_str().filter(|s| !s.trim().is_empty()) {
        let first = prompts.first_mut()?;
        first["question"] = json!(format!("{title}\n\n{}", first["question"].as_str()?));
    }
    Some(Value::Array(prompts))
}

fn mixed_content(
    params: &Value,
    typed: &Value,
    custom: Option<&Value>,
    fields: &Value,
) -> Option<Value> {
    let mut out = elicitation::content(params, typed, fields)?;
    if let Some(custom) = custom {
        for question in custom.as_array()? {
            let key = question["id"].as_str()?;
            if !fields[key].is_null() {
                out[key] = fields[key].clone();
            }
        }
    }
    Some(out)
}

pub(super) async fn collect(
    job: &Job,
    state: &mut Turn<'_>,
    raw: &Value,
) -> Result<Option<questions::Answers>> {
    let Ok(mut prompts) = questions::normalize_questions(raw) else {
        return Ok(None);
    };
    for q in &mut prompts {
        if q["multiSelect"] == true && q["allowCustomAnswer"] != false {
            q["allowCustomAnswer"] = json!(true);
            if q.get("allowCustomAnswerWithOptions").is_none() {
                q["allowCustomAnswerWithOptions"] = json!(true);
            }
        }
    }
    questions::ask_normalized(job, state, prompts).await
}

fn is_choice(field: &Value) -> bool {
    matches!(field["type"].as_str(), Some("string" | "multiselect"))
}

fn custom_allowed(field: &Value) -> Option<bool> {
    ["allowCustomAnswer", "custom", "isOther", "allowOther"]
        .into_iter()
        .filter_map(|k| field.get(k))
        .find(|value| !value.is_null())
        .map_or(Some(false), Value::as_bool)
}

fn field_key(field: &Value) -> Option<&str> {
    ["key", "name", "id"]
        .into_iter()
        .find_map(|k| field[k].as_str())
}

fn unsupported(field: &Value) -> bool {
    field["hidden"] == true
        || field
            .get("when")
            .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
        || field.get("url").is_some()
        || matches!(
            field["type"].as_str(),
            Some("external" | "password" | "secret")
        )
        || matches!(
            field["format"].as_str(),
            Some("password" | "secret" | "token")
        )
        || ["isSecret", "secret", "sensitive", "writeOnly"]
            .iter()
            .any(|key| field[*key] == true)
        || field_key(field).is_some_and(|key| {
            matches!(
                key.to_ascii_lowercase().as_str(),
                "password" | "secret" | "token" | "apikey" | "api_key" | "access_token"
            )
        })
}

async fn ask_questions(
    job: &Job,
    state: &mut Turn<'_>,
    questions: &Value,
) -> Result<Option<Value>> {
    Ok(collect(job, state, questions).await?.map(|mut answers| {
        if let Some(map) = answers.fields.as_object_mut() {
            map.retain(|_, v| !v.is_null());
        }
        answers.fields
    }))
}

fn native_questions(form: &Value, fields: &[Value]) -> Option<Value> {
    let mut questions = Vec::with_capacity(fields.len());
    let mut ids = HashSet::new();
    for field in fields {
        let key = field_key(field)?;
        if key.trim().is_empty() || key.len() > 256 || !ids.insert(key) {
            return None;
        }
        let title = field["title"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| questions::prompt(field))
            .unwrap_or(key);
        let mut prompt = field["description"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(title)
            .to_owned();
        if questions.is_empty()
            && let Some(message) = form["title"].as_str().filter(|s| !s.trim().is_empty())
        {
            prompt = format!("{message}\n\n{prompt}");
        }
        let multi = field["type"] == "multiselect";
        let custom = custom_allowed(field)?;
        if multi || field.get("options").is_some() {
            let options = field["options"].as_array()?;
            if options.len() > 128
                || (options.is_empty() && !custom)
                || options
                    .iter()
                    .any(|o| !o["value"].is_string() || !o["label"].is_string())
            {
                return None;
            }
        }
        let mut q = json!({
            "id":key, "header":title, "question":prompt, "multiSelect":multi,
            "required":field["required"] == true || field["minItems"].as_u64().is_some_and(|n| n > 0),
            "options":field["options"],
            "allowCustomAnswer":custom || field.get("options").is_none()
        });
        for (from, to) in [
            ("minItems", "minSelections"),
            ("maxItems", "maxSelections"),
            ("maxLength", "maxCustomLength"),
            (
                "allowCustomAnswerWithOptions",
                "allowCustomAnswerWithOptions",
            ),
        ] {
            if let Some(value) = field.get(from) {
                q[to] = value.clone();
            }
        }
        if let Some(default) = field.get("default") {
            let key = if multi {
                "initialAnswers"
            } else {
                "initialAnswer"
            };
            q[key] = default.clone();
        }
        questions.push(q);
    }
    Some(Value::Array(questions))
}

fn mixed_params(form: &Value, fields: &[Value]) -> Option<(Value, Option<Value>)> {
    let mut properties = serde_json::Map::new();
    let mut required = vec![];
    let mut custom = vec![];
    let mut keys = HashSet::new();
    for field in fields {
        let key = field_key(field)?;
        if !keys.insert(key) {
            return None;
        }
        if is_choice(field) && custom_allowed(field)? && field.get("options").is_some() {
            custom.push(field.clone());
            continue;
        }
        if field["required"] == true {
            required.push(key);
        }
        let mut spec = field.clone();
        match field["type"].as_str()? {
            "boolean" | "integer" | "number" => {}
            "string" | "multiselect" => {
                let multi = field["type"] == "multiselect";
                if multi || field.get("options").is_some() {
                    let options = field["options"].as_array()?;
                    let choices = options.iter().map(|o| json!({
                        "const":o["value"], "title":o["label"], "description":o["description"],
                    })).collect::<Vec<_>>();
                    if multi {
                        spec["type"] = json!("array");
                        spec["items"] = json!({"type":"string","anyOf":choices});
                    } else {
                        spec["oneOf"] = Value::Array(choices);
                    }
                }
            }
            _ => return None,
        }
        properties.insert(key.to_owned(), spec);
    }
    let params = json!({
        "message":form["title"],
        "requestedSchema":{"type":"object","properties":properties,"required":required}
    });
    let questions = if custom.is_empty() {
        None
    } else {
        Some(native_questions(&Value::Null, &custom)?)
    };
    Some((params, questions))
}

#[cfg(test)]
mod live_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_questions_and_native_fields_preserve_identifiers() {
        let q = json!({"id":"color","question":"Color?"});
        for form in [
            q.clone(),
            json!({"questions":q}),
            json!({"question":q}),
            json!({"fields":[q]}),
            json!({"field":q}),
        ] {
            assert_eq!(
                fields(&form).map(|(_, items)| items),
                Some(std::slice::from_ref(&q))
            );
        }
        assert!(fields(&json!({"field":{"key":"secret","type":"string"}})).is_none());
        assert!(fields(&json!({"title":"Empty form","fields":[]})).is_none());
    }

    #[test]
    fn native_form_preserves_option_values_defaults_and_custom_answers() -> Result {
        let fields = [
            json!({"key":"color","type":"string","title":"Color","description":"Which color?",
                "options":[{"value":"b","label":"Blue"}],"custom":true,"default":"other"}),
            json!({"key":"targets","type":"multiselect","minItems":1,
                "options":[{"value":"w","label":"Web"}],"default":["w"]}),
        ];
        let questions =
            native_questions(&json!({"title":"Questions"}), &fields).ok_or("invalid questions")?;
        assert_eq!(questions[0]["id"], "color");
        assert_eq!(questions[0]["question"], "Questions\n\nWhich color?");
        assert_eq!(questions[0]["allowCustomAnswer"], true);
        assert_eq!(questions[0]["initialAnswer"], "other");
        assert_eq!(
            questions[0]["options"][0],
            json!({"value":"b","label":"Blue"})
        );
        assert_eq!(questions[1]["multiSelect"], true);
        assert_eq!(questions[1]["required"], true);
        assert_eq!(questions[1]["allowCustomAnswer"], false);
        assert_eq!(questions[1]["initialAnswers"], json!(["w"]));
        assert!(native_questions(&Value::Null, &[fields[0].clone(), fields[0].clone()]).is_none());
        Ok(())
    }

    #[test]
    fn mixed_form_keeps_custom_suggestions_out_of_closed_enums() -> Result {
        let fields = [
            json!({"key":"count","type":"integer"}),
            json!({"key":"target","type":"string","custom":true,"options":[{"value":"a","label":"Alpha"}]}),
        ];
        let (schema, custom) = mixed_params(&Value::Null, &fields).ok_or("mixed form")?;
        let props = &schema["requestedSchema"]["properties"];
        assert_eq!(props["count"]["type"], "integer");
        assert!(props.get("target").is_none());
        let questions = custom.ok_or("missing suggestions")?;
        assert_eq!(questions[0]["allowCustomAnswer"], true);
        assert_eq!(questions[0]["options"][0]["value"], "a");
        let mut duplicate = fields;
        duplicate[1]["key"] = json!("count");
        assert!(mixed_params(&Value::Null, &duplicate).is_none());
        Ok(())
    }

    #[test]
    fn typed_form_preserves_bounds_and_converts_choices_to_schema() -> Result {
        let fields = [
            json!({"key":"count","type":"integer","minimum":1,"default":2,"required":true}),
            json!({"key":"enable","type":"boolean","default":false}),
            json!({"key":"tags","type":"multiselect","options":[{"label":"Red","value":"r"}]}),
        ];
        let (params, custom) =
            mixed_params(&json!({"title":"Settings"}), &fields).ok_or("invalid schema")?;
        assert!(custom.is_none());
        let schema = &params["requestedSchema"];
        assert_eq!(params["message"], "Settings");
        assert_eq!(schema["required"], json!(["count"]));
        assert_eq!(schema["properties"]["count"]["minimum"], 1);
        assert_eq!(schema["properties"]["enable"]["default"], false);
        assert_eq!(
            schema["properties"]["tags"]["items"]["anyOf"][0]["const"],
            "r"
        );
        for field in [
            json!({"type":"external","url":"https://example.org"}),
            json!({"type":"string","hidden":true}),
            json!({"type":"string","when":[{"key":"x","op":"eq","value":true}]}),
            json!({"key":"access_token","type":"string"}),
        ] {
            assert!(unsupported(&field));
        }
        Ok(())
    }
}
