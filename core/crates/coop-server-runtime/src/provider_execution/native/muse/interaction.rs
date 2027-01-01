use super::*;
use std::collections::HashSet;

const FREE_TEXT_LIMIT: usize = 500;

fn prompts(raw: &Value) -> Option<Value> {
    let mut questions = raw
        .as_array()
        .filter(|v| (1..=64).contains(&v.len()))?
        .clone();
    let mut ids = HashSet::new();
    for q in &mut questions {
        let id = q["id"].as_str().or_else(|| q["questionId"].as_str())?;
        if id.trim().is_empty() || !ids.insert(id.to_owned()) {
            return None;
        }
        let multi = match q["selection"]["mode"].as_str() {
            Some("multiple") => true,
            Some("single") => false,
            None => q["multiSelect"] == true || q["multiple"] == true || q["allowMultiple"] == true,
            _ => return None,
        };
        q["multiSelect"] = json!(multi);
        q["multiple"] = json!(multi);
        q["required"] = json!(true);
        // MSP accepts either selected labels or one freeText, never a mixture.
        let custom = questions::allows_custom(q).ok()?;
        q["allowCustomAnswer"] =
            json!(q["options"].as_array().is_none_or(Vec::is_empty) || custom != Some(false));
        q["allowCustomAnswerWithOptions"] = json!(false);
        q["maxCustomLength"] = json!(FREE_TEXT_LIMIT);
        for key in ["minSelections", "maxSelections"] {
            if let Some(limit) = q["selection"].get(key).filter(|v| !v.is_null()) {
                q[key] = json!(limit.as_u64()?);
            }
        }
        // MSP identifies an option by its exact label, including whitespace.
        if let Some(options) = q["options"].as_array_mut() {
            let mut labels = HashSet::new();
            let mut values = HashSet::new();
            for option in options {
                let label = option
                    .as_str()
                    .or_else(|| option["label"].as_str())?
                    .to_owned();
                if label.trim().is_empty() || !labels.insert(label.clone()) {
                    return None;
                }
                if option.is_string() {
                    *option = json!({"label":label});
                }
                if option.get("value").is_none() {
                    option["value"] = json!(label);
                }
                let value = option["value"].as_str()?;
                if value.trim().is_empty() || !values.insert(value.to_owned()) {
                    return None;
                }
            }
        }
    }
    Some(Value::Array(questions))
}

fn answer(q: &Value, values: &[String]) -> Option<Value> {
    let id = q["id"].as_str().or_else(|| q["questionId"].as_str())?;
    let options = q["options"].as_array().map_or(&[][..], Vec::as_slice);
    if values.is_empty() || values.iter().collect::<HashSet<_>>().len() != values.len() {
        return None;
    }
    let Some(labels) = values
        .iter()
        .map(|v| {
            let option = options
                .iter()
                .find(|o| o["value"] == v.as_str() && !questions::is_custom_placeholder(q, o))?;
            option["label"].as_str()
        })
        .collect::<Option<Vec<_>>>()
    else {
        let [text] = values else { return None };
        return (q["allowCustomAnswer"] != false
            && !text.trim().is_empty()
            && text.chars().count() <= FREE_TEXT_LIMIT)
            .then(|| json!({"questionId":id,"freeText":text}));
    };
    let min = q["minSelections"].as_u64().unwrap_or(1);
    let max = q["maxSelections"].as_u64().unwrap_or(options.len() as u64);
    if !(min..=max).contains(&(labels.len() as u64)) {
        return None;
    }
    if q["multiSelect"] == true {
        return Some(json!({"questionId":id,"selectedLabels":labels}));
    }
    (labels.len() == 1).then(|| json!({"questionId":id,"selectedLabel":labels[0]}))
}

async fn approval(
    machine: &MuseSessionMachine,
    native: &str,
    job: &Job,
    state: &mut Turn<'_>,
    q: &Value,
) -> Result<String> {
    if job.access.read_only || !state.has_started() || *job.cancel.borrow() {
        return Ok("decline".into());
    }
    let title = ["title", "prompt", "toolName"]
        .iter()
        .find_map(|key| q[*key].as_str().filter(|s| !s.trim().is_empty()))
        .unwrap_or("Muse requests permission for an unspecified action.");
    let mut prompt = title.to_owned();
    if q["subject"].is_object() {
        prompt.push_str(&format!("\n{}", q["subject"]));
    } else if let Some(args) = q["rawArgs"].as_str() {
        prompt.push_str(&format!("\n{args}"));
    }
    let mut decisions = Vec::new();
    for &decision in permission::SESSION {
        if let Some(choice) = machine.approval_choice(native, decision) {
            if decision == "acceptForSession" {
                if q["protectedWrite"] == true {
                    continue;
                }
                if let Some(preview) = choice["rulePreview"].as_str() {
                    prompt.push_str(&format!("\n{preview}"));
                }
            }
            decisions.push(decision);
        }
    }
    if !decisions.contains(&"accept") && !decisions.contains(&"acceptForSession") {
        return Ok("decline".into());
    }
    if full(job)
        && decisions.contains(&"accept")
        && q["protectedWrite"] != true
        && q["judgeEscalated"] != true
        && matches!(
            q["subject"]["kind"].as_str(),
            Some("shell" | "fileAccess" | "network" | "unixSocket" | "process" | "tool")
        )
    {
        return Ok("accept".into());
    }
    Ok(
        permission::ask_decision(job, state, "muse", &prompt, &decisions)
            .await?
            .unwrap_or_else(|| "cancel".into()),
    )
}

pub(super) async fn respond(
    machine: &mut MuseSessionMachine,
    job: &Job,
    state: &mut Turn<'_>,
    q: &Value,
) -> Result<Value> {
    let cmd = format!("interaction:{:032x}", rand::random::<u128>());
    let response = if q["type"] == "question" {
        let native = q["userInputId"].as_str().ok_or("missing Muse question")?;
        let answers = if state.has_started()
            && let Some(raw) = prompts(&q["questions"])
            && let Some(a) = questions::ask(job, state, &raw).await?
        {
            let encoded = a
                .ordered
                .iter()
                .enumerate()
                .map(|(i, v)| answer(&raw[i], v))
                .collect::<Option<Vec<_>>>();
            if encoded.is_none() {
                tracing::warn!(
                    limit = FREE_TEXT_LIMIT,
                    "Invalid Muse selection or oversized free text"
                );
            }
            encoded
        } else {
            None
        };
        match answers {
            Some(answers) => machine.answer_user_input(&cmd, native, Value::Array(answers)),
            None => machine.cancel_user_input(&cmd, native),
        }
    } else {
        let native = q["approvalId"].as_str().ok_or("missing Muse approval")?;
        let decision = approval(machine, native, job, state, q).await?;
        machine.decide_approval(&cmd, native, &decision)
    }
    .map_err(|_| "Muse interaction rejected")?;
    Ok(response.frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muse_answers_preserve_labels_and_enforce_selection_bounds() -> Result {
        let raw = prompts(&json!([
            {"id":"one","question":"First","selection":{"mode":"single"},"options":[{"label":"A"},{"label":"B","value":"id-b"}]},
            {"id":"many","question":"Many","selection":{"mode":"multiple","minSelections":2,"maxSelections":2},
             "options":["A","B","C"]}
        ]))
        .ok_or("invalid questions")?;
        let fields = questions::normalize_questions(&raw)?;
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[1]["multiSelect"], true);
        assert_eq!(fields[1]["minSelections"], 2);
        assert_eq!(fields[1]["maxSelections"], 2);
        for question in fields {
            assert_eq!(question["allowCustomAnswerWithOptions"], false);
            assert_eq!(question["maxCustomLength"], 500);
        }
        assert_eq!(
            answer(&raw[0], &["id-b".into()]),
            Some(json!({"questionId":"one","selectedLabel":"B"}))
        );
        assert_eq!(
            answer(&raw[0], &["Other".into()]),
            Some(json!({"questionId":"one","freeText":"Other"}))
        );
        assert_eq!(
            answer(&raw[1], &["B".into(), "A".into()]),
            Some(json!({"questionId":"many","selectedLabels":["B","A"]}))
        );
        assert!(answer(&raw[1], &["B".into()]).is_none());
        assert!(answer(&raw[1], &["A".into(), "A".into()]).is_none());
        assert!(answer(&raw[1], &["A".into(), "B".into(), "C".into()]).is_none());
        assert!(answer(&raw[0], &["x".repeat(501)]).is_none());
        assert!(answer(&raw[1], &["A".into(), "free".into()]).is_none());
        assert!(answer(&raw[1], &["  ".into()]).is_none());
        assert_eq!(
            answer(&raw[1], &["写".repeat(500)]),
            Some(json!({"questionId":"many","freeText":"写".repeat(500)}))
        );
        assert!(answer(&raw[1], &["写".repeat(501)]).is_none());
        assert!(prompts(&json!([{"id":"q","selection":{"minSelections":-1}}])).is_none());
        assert!(prompts(&json!([{"id":"q"},{"id":"q"}])).is_none());
        Ok(())
    }

    #[test]
    fn typed_placeholder_is_free_text_unless_the_choice_is_concrete() -> Result {
        let mut prompt = prompts(&json!([{"id":"q","question":"Pick","options":[
            {"label":"Other","isOther":true,"value":"other","preview":"  "}
        ]}]))
        .ok_or("invalid question")?;
        let q = &mut prompt[0];
        let answer_other = |q: &Value| answer(q, &["other".into()]);
        assert_eq!(
            answer_other(q),
            Some(json!({"questionId":"q","freeText":"other"}))
        );
        let selected = Some(json!({"questionId":"q","selectedLabel":"Other"}));
        let closed = prompts(&json!([{
            "id":"q", "question":"Pick", "options":q["options"], "custom":false
        }]))
        .ok_or("invalid closed question")?;
        assert_eq!(answer_other(&closed[0]), selected);
        assert!(answer(&closed[0], &["free".into()]).is_none());
        q["options"][0]["preview"] = json!("Alternative");
        assert_eq!(answer_other(q), selected);
        Ok(())
    }
}
