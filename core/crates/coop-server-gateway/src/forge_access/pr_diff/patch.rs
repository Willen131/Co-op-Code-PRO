use super::*;

pub(super) fn raw(patch: &str, path: Option<&str>, cursor: Option<&str>) -> Output {
    if !patch.is_empty() && !patch.starts_with("diff --git ") {
        return Err(unavailable());
    }
    let patch = if let Some(path) = path {
        let first = format!("diff --git a/{path} b/{path}");
        let mut starts = patch
            .match_indices("diff --git ")
            .filter_map(|(i, _)| (i == 0 || patch.as_bytes()[i - 1] == b'\n').then_some(i))
            .peekable();
        let mut found = None;
        while let Some(i) = starts.next() {
            let section = &patch[i..starts.peek().copied().unwrap_or(patch.len())];
            if section.lines().next() == Some(first.as_str())
                || section
                    .lines()
                    .skip(1)
                    .take_while(|s| !s.starts_with("@@"))
                    .any(|line| {
                        line.strip_prefix("rename to ")
                            .or_else(|| line.strip_prefix("+++ b/"))
                            .or_else(|| line.strip_prefix("--- a/"))
                            == Some(path)
                    })
            {
                found = Some(section);
                break;
            }
        }
        found.ok_or_else(invalid)?
    } else {
        if cursor.is_some() {
            return Err(invalid());
        }
        patch
    };
    Ok(json!({"patch":patch,"truncated":false,"nextCursor":null}))
}

pub(super) fn header(
    old: &str,
    new: &str,
    added: Option<&str>,
    deleted: Option<&str>,
    edited: bool,
) -> Result<String> {
    if !safe_path(old) || !safe_path(new) {
        return Err(unavailable());
    }
    let quote = |s: String| {
        if s.contains('"') {
            format!("\"{}\"", s.replace('"', "\\\""))
        } else {
            s
        }
    };
    let a = quote(format!("a/{old}"));
    let b = quote(format!("b/{new}"));
    let mut out = format!("diff --git {a} {b}\n");
    if let Some(mode) = added {
        out.push_str(&format!("new file mode {mode}\n"))
    }
    if let Some(mode) = deleted {
        out.push_str(&format!("deleted file mode {mode}\n"))
    }
    if old != new {
        out.push_str(&format!(
            "similarity index {}%\nrename from {}\nrename to {}\n",
            if edited { 0 } else { 100 },
            quote(old.into()),
            quote(new.into())
        ));
    }
    out.push_str(&format!(
        "--- {}\n+++ {}\n",
        if added.is_some() { "/dev/null" } else { &a },
        if deleted.is_some() { "/dev/null" } else { &b }
    ));
    Ok(out)
}

impl Diff<'_> {
    pub(super) async fn gitlab_page(&self, client: &Client) -> Output {
        if self.path.is_some() {
            return Err(invalid());
        }
        let page = self
            .cursor
            .unwrap_or("1")
            .parse::<usize>()
            .map_err(|_| invalid())?;
        let (path, size) = match self.commit {
            Some(sha) => (format!("repository/commits/{sha}/diff"), 100),
            None => (format!("merge_requests/{}/diffs", self.number), 30),
        };
        let bytes = self
            .get_optional(
                client,
                &format!("{path}?per_page={size}&page={page}"),
                bitbucket::MAX_RESPONSE_BYTES,
            )
            .await?;
        let legacy = bytes.is_none();
        let data: Value = match bytes {
            Some(raw) => serde_json::from_slice(&raw).map_err(|_| unavailable())?,
            None if page == 1 && self.commit.is_none() => {
                self.json(
                    client,
                    &format!(
                        "merge_requests/{}/changes?access_raw_diffs=true",
                        self.number
                    ),
                )
                .await?
            }
            None => return Err(unavailable()),
        };
        let rows = (if legacy { &data["changes"] } else { &data })
            .as_array()
            .ok_or_else(unavailable)?;
        let mut patch = String::new();
        let mut truncated = legacy && data["overflow"] == true;
        for row in rows {
            let (Some(old), Some(new)) = (row["old_path"].as_str(), row["new_path"].as_str())
            else {
                truncated = true;
                continue;
            };
            let hunks = row["diff"].as_str().unwrap_or_default();
            let withheld =
                hunks.is_empty() && (row["collapsed"] == true || row["too_large"] == true);
            truncated |= withheld;
            let mode = |key: &str| {
                row[key]
                    .as_str()
                    .filter(|v| v.len() == 6 && v.bytes().all(|b| matches!(b, b'0'..=b'7')))
                    .unwrap_or("100644")
            };
            let section = header(
                old,
                new,
                (row["new_file"] == true).then(|| mode("b_mode")),
                (row["deleted_file"] == true).then(|| mode("a_mode")),
                withheld || !hunks.is_empty(),
            )?;
            patch.push_str(&section);
            patch.push_str(hunks);
            if !patch.ends_with('\n') {
                patch.push('\n')
            }
            if patch.len() > forgejo::FORGEJO_MAX_OUTPUT_BYTES {
                return Err(unavailable());
            }
        }
        let next = (!legacy && rows.len() >= size).then(|| (page + 1).to_string());
        let mut result = json!({"patch":patch,"truncated":truncated,"nextCursor":next});
        if !legacy && self.commit.is_none() && page == 1 {
            result["withheldFilesReadable"] = json!(true)
        }
        Ok(result)
    }
}
