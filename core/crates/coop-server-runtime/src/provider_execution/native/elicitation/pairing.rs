//! A form may describe one choice as two properties. Resolve by identity, not
//! iteration order, and leave both properties visible when names are ambiguous.
use super::*;

fn refers_to(main: &Value, extra: &Value, properties: &Value, only_pair: bool) -> bool {
    let Some(id) = main["id"].as_str() else {
        return false;
    };
    let Some(other) = extra["id"].as_str() else {
        return false;
    };
    let tag = other.to_ascii_lowercase();
    let name = id.to_ascii_lowercase();
    for (word, suffix) in [("other", "Other"), ("custom", "Custom")] {
        if (only_pair && tag == word)
            || tag == format!("{name}_{word}")
            || tag == format!("{word}_{name}")
            || tag == format!("{name}-{word}")
            || other == format!("{id}{suffix}")
        {
            return true;
        }
    }
    let spec = &properties[other];
    let primary = &properties[id];
    [&spec["description"], &spec["title"]]
        .into_iter()
        .filter_map(Value::as_str)
        .any(|text| {
            let Some((prefix, target)) = text.split_once([':', '：']) else {
                return false;
            };
            let prefix = prefix.to_ascii_lowercase();
            let target = target.trim().trim_matches(['"', '\'', '`']);
            [
                "other",
                "custom",
                "free-form",
                "free form",
                "其他",
                "自定义",
            ]
            .iter()
            .any(|word| prefix.contains(word))
                && [
                    Some(id),
                    primary["title"].as_str(),
                    primary["description"].as_str(),
                ]
                .into_iter()
                .flatten()
                .any(|s| s.trim().eq_ignore_ascii_case(target))
        })
}

fn is_other(option: &Value) -> bool {
    option["isOther"] == true
        || [&option["value"], &option["label"]]
            .into_iter()
            .filter_map(Value::as_str)
            .any(|s| {
                let prefix = s.split(['(', '（']).next().unwrap_or_default().trim();
                matches!(
                    prefix.to_lowercase().as_str(),
                    "other"
                        | "others"
                        | "custom"
                        | "custom input"
                        | "other option"
                        | "其他"
                        | "其它"
                        | "自定义"
                        | "自定义输入"
                        | "手动输入"
                        | "自由输入"
                        | "annat"
                        | "övrigt"
                        | "その他"
                        | "기타"
                        | "autre"
                        | "otro"
                        | "otra"
                        | "sonstiges"
                        | "andere"
                        | "outro"
                        | "outra"
                        | "другое"
                )
            })
}

fn combine(main: &mut Value, extra: &Value) -> Option<()> {
    let mut initial = if main["multiSelect"] == true {
        main["initialAnswers"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    } else {
        main["maxSelections"] = json!(1);
        main.as_object_mut()?
            .remove("initialAnswer")
            .into_iter()
            .collect()
    };
    let mut placeholder = false;
    for option in main["options"].as_array_mut()? {
        if is_other(option) {
            option["isOther"] = json!(true);
            initial.retain(|answer| answer != &option["value"]);
            placeholder = true;
        }
    }
    if let Some(text) = extra.get("initialAnswer") {
        initial.push(text.clone());
    }
    if !initial.is_empty() {
        main["initialAnswers"] = Value::Array(initial);
    } else {
        main.as_object_mut()?.remove("initialAnswers");
    }
    main["multiSelect"] = json!(true);
    main["allowCustomAnswer"] = json!(true);
    main["allowCustomAnswerWithOptions"] = json!(true);
    main["pairedOptions"] = json!(true);
    main["requireOption"] = json!(main["required"] == true && !placeholder);
    // Local routing only. The native projection normalizes the public question.
    main["pairedField"] = extra["id"].clone();
    for key in [
        "customPattern",
        "additionalPattern",
        "minCustomLength",
        "maxCustomLength",
    ] {
        if let Some(value) = extra.get(key) {
            main[key] = value.clone();
        }
    }
    Some(())
}

pub(super) fn merge(questions: &mut Vec<Value>, properties: &Value) -> Option<()> {
    let choices: Vec<_> = questions
        .iter()
        .enumerate()
        .filter_map(|(i, q)| {
            let spec = &properties[q["id"].as_str()?];
            let field = if spec["type"] == "array" {
                &spec["items"]
            } else {
                spec
            };
            (choices::enumerated(field) && q["allowCustomAnswer"] == false).then_some(i)
        })
        .collect();
    let mut pairs = Vec::new();
    for (i, extra) in questions.iter().enumerate() {
        let spec = &properties[extra["id"].as_str()?];
        if spec["type"] != "string" || extra["required"] == true || choices::enumerated(spec) {
            continue;
        }
        let mut matches = choices
            .iter()
            .copied()
            .filter(|index| refers_to(&questions[*index], extra, properties, questions.len() == 2));
        if let Some(index) = matches.next()
            && matches.next().is_none()
        {
            pairs.push((index, i));
        }
    }
    let mut removed = HashSet::new();
    for &(index, i) in &pairs {
        if pairs.iter().filter(|(main, _)| *main == index).count() != 1 {
            continue;
        }
        let extra = questions[i].clone();
        combine(&mut questions[index], &extra)?;
        removed.insert(extra["id"].clone());
    }
    questions.retain(|q| !removed.contains(&q["id"]));
    Some(())
}

pub(super) fn split(q: &Value, properties: &Value, raw: &Value, out: &mut Value) -> Option<()> {
    let id = q["id"].as_str()?;
    let other = q["pairedField"].as_str()?;
    let options = q["options"].as_array()?;
    let mut preset = Vec::new();
    for answer in raw
        .as_array()
        .map_or(std::slice::from_ref(raw), Vec::as_slice)
    {
        if options
            .iter()
            .any(|opt| opt["isOther"] != true && opt["value"] == *answer)
        {
            preset.push(answer.clone());
        } else if out.get(other).is_none() {
            out[other] = typed_answer(&properties[other], answer)?;
        } else {
            return None;
        }
    }
    if preset.is_empty() {
        if q["required"] != true {
            return Some(());
        }
        let placeholder = options.iter().find(|opt| opt["isOther"] == true)?;
        preset.push(placeholder["value"].clone());
    }
    let spec = &properties[id];
    let answer = if spec["type"] == "array" {
        Value::Array(preset)
    } else if preset.len() == 1 {
        preset.pop()?
    } else {
        return None;
    };
    out[id] = typed_answer(spec, &answer)?;
    Some(())
}
