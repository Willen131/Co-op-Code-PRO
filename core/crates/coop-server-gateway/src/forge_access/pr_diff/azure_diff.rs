use super::*;
use coop_scm::{RemoteRepositoryRef, azure::AZURE_REST_API_VERSION as VERSION};

const FILE_BYTES: usize = 512 * 1024;
const PAGE_BYTES: usize = 256 * 1024;
const PAGE_FILES: usize = 32;

pub(super) fn base(
    remote: &RemoteRepositoryRef,
    host: Option<&str>,
    repository: &str,
) -> Result<Url> {
    let org = &remote.owner;
    let project = remote.project.as_deref().ok_or_else(invalid)?;
    let repo = &remote.repo;
    if [org.as_str(), project, repo]
        .iter()
        .any(|part| !safe_path(part) || part.contains('/'))
    {
        return Err(invalid());
    }
    let encode = gitlab::encode_project_path;
    let canonical = format!("{org}/{project}/_git/{repo}");
    let web = format!("{}/{}/_git/{}", encode(org), encode(project), encode(repo));
    let host = host.unwrap_or("dev.azure.com").to_ascii_lowercase();
    let matches = |value: &str| repository.eq_ignore_ascii_case(value);
    let ok = match host.as_str() {
        "dev.azure.com" => matches(&canonical) || matches(&web),
        "ssh.dev.azure.com" | "vs-ssh.visualstudio.com" => {
            matches(&format!("v3/{org}/{project}/{repo}"))
        }
        _ if host.eq_ignore_ascii_case(&format!("{org}.visualstudio.com")) => {
            let key = format!("{project}/_git/{repo}");
            matches(&key) || matches(&format!("DefaultCollection/{key}"))
        }
        _ => false,
    };
    if !ok {
        return Err(invalid());
    }
    Url::parse(&format!(
        "https://dev.azure.com/{}/{}/_apis/git/repositories/{}/",
        encode(org),
        encode(project),
        encode(repo)
    ))
    .map_err(|_| invalid())
}

fn decimal(value: &str) -> Result<usize> {
    value
        .parse::<usize>()
        .ok()
        .filter(|n| n.to_string() == value && *n <= i32::MAX as usize)
        .ok_or_else(invalid)
}

impl Diff<'_> {
    pub(super) async fn azure_page(&self, client: &Client) -> Output {
        let (pin, mut skip) = match self.cursor {
            Some(s) => {
                let (iteration, file) = s.split_once(':').ok_or_else(invalid)?;
                (Some(decimal(iteration)?), decimal(file)?)
            }
            None => (None, 0),
        };
        let root = format!("pullRequests/{}/iterations", self.number);
        let (id, base, head) = if let Some(head) = self.commit {
            if pin.is_some_and(|id| id != 0) {
                return Err(invalid());
            }
            let meta = self
                .json(client, &format!("commits/{head}?api-version={VERSION}"))
                .await?;
            if meta["commitId"] != head {
                return Err(invalid());
            }
            let parent = meta["parents"][0]
                .as_str()
                .filter(|s| sha(s))
                .ok_or_else(unavailable)?;
            (0, parent.to_owned(), head.to_owned())
        } else {
            let iterations = self
                .json(client, &format!("{root}?api-version={VERSION}"))
                .await?;
            let rows = iterations["value"].as_array().ok_or_else(unavailable)?;
            let iteration = rows
                .iter()
                .filter_map(|v| {
                    let id = v["id"]
                        .as_u64()
                        .filter(|n| *n > 0 && *n <= i32::MAX as u64)?
                        as usize;
                    pin.is_none_or(|p| p == id).then_some((id, v))
                })
                .max_by_key(|(id, _)| *id);
            let Some((id, it)) = iteration else {
                return if pin.is_none() && rows.is_empty() && self.path.is_none() {
                    Ok(json!({"patch":"","truncated":false,"nextCursor":null}))
                } else {
                    Err(invalid())
                };
            };
            let commit = |key: &str| {
                it[key]["commitId"]
                    .as_str()
                    .filter(|v| sha(v))
                    .ok_or_else(unavailable)
            };
            (
                id,
                commit("commonRefCommit")?.to_owned(),
                commit("sourceRefCommit")?.to_owned(),
            )
        };
        let mut patch = String::new();
        let mut truncated = false;
        for _ in 0..32 {
            let top = if self.path.is_some() {
                1000
            } else {
                PAGE_FILES
            };
            let path = if self.commit.is_some() {
                format!(
                    "commits/{head}/changes?$top={}&$skip={skip}&api-version={VERSION}",
                    top + 1
                )
            } else {
                format!("{root}/{id}/changes?$top={top}&$skip={skip}&api-version={VERSION}")
            };
            let page = self.json(client, &path).await?;
            let (rows, mut next) = if self.commit.is_some() {
                let rows = page["changes"].as_array().ok_or_else(unavailable)?;
                (
                    &rows[..rows.len().min(top)],
                    (rows.len() > top).then_some((skip + top) as u64),
                )
            } else {
                (
                    page["changeEntries"]
                        .as_array()
                        .ok_or_else(unavailable)?
                        .as_slice(),
                    page["nextSkip"].as_u64().filter(|v| *v > 0),
                )
            };
            if next.is_some_and(|n| n <= skip as u64 || n > i32::MAX as u64) {
                return Err(unavailable());
            }
            for (index, row) in rows.iter().enumerate() {
                if self.path.is_none() && (index >= PAGE_FILES || patch.len() >= PAGE_BYTES) {
                    next = Some((skip + index) as u64);
                    break;
                }
                let item = &row["item"];
                if item["isFolder"] == true
                    || item["gitObjectType"]
                        .as_str()
                        .is_some_and(|s| !s.eq_ignore_ascii_case("blob"))
                {
                    continue;
                }
                let kind = row["changeType"].as_str().unwrap_or_default();
                let has = |name: &str| kind.split(',').any(|s| s.trim().eq_ignore_ascii_case(name));
                let deleted = has("delete");
                let source = row["sourceServerItem"]
                    .as_str()
                    .or_else(|| row["originalPath"].as_str());
                let new = item["path"]
                    .as_str()
                    .or_else(|| source.filter(|_| deleted))
                    .ok_or_else(unavailable)?
                    .trim_start_matches('/');
                let old = source.unwrap_or(new).trim_start_matches('/');
                if self.path.is_some_and(|v| v != new && v != old) {
                    continue;
                }
                let added = has("add") && new == old && !deleted;
                let mut section = patch::header(
                    old,
                    new,
                    added.then_some("100644"),
                    deleted.then_some("100644"),
                    has("edit"),
                )?;
                if old == new || has("edit") {
                    let (before, after) = tokio::try_join!(
                        self.item(client, old, &base, added),
                        self.item(client, new, &head, deleted)
                    )?;
                    if let (Some(a), Some(b)) = (before, after) {
                        truncated |= append_hunk(&mut section, &a, &b);
                    } else {
                        section.push_str(&format!("Binary files a/{old} and b/{new} differ\n"));
                        truncated = true;
                    }
                }
                patch.push_str(&section);
                if self.path.is_some() {
                    return Ok(json!({"patch":patch,"truncated":truncated,"nextCursor":null}));
                }
            }
            if self.path.is_none() {
                return Ok(
                    json!({"patch":patch,"truncated":truncated,"nextCursor":next.map(|n|format!("{id}:{n}"))}),
                );
            }
            skip = next.ok_or_else(invalid)? as usize;
        }
        Err(unavailable())
    }

    async fn item(
        &self,
        client: &Client,
        path: &str,
        commit: &str,
        empty: bool,
    ) -> Result<Option<String>> {
        if empty {
            return Ok(Some(String::new()));
        }
        let path = gitlab::encode_project_path(path);
        let url = format!(
            "items?path=%2F{path}&versionDescriptor.versionType=commit&versionDescriptor.version={commit}\
            &includeContent=true&includeContentMetadata=true&$format=json&api-version={VERSION}"
        );
        let item = self.json(client, &url).await?;
        if item["contentMetadata"]["isBinary"] == true {
            return Ok(None);
        }
        let data = item["content"].as_str().ok_or_else(unavailable)?;
        Ok((!data.contains('\0')).then(|| data.to_owned()))
    }
}

fn range(start: usize, count: usize) -> String {
    match count {
        0 => format!("{start},0"),
        1 => (start + 1).to_string(),
        _ => format!("{},{count}", start + 1),
    }
}

fn append_hunk(out: &mut String, a: &str, b: &str) -> bool {
    if a.len() > FILE_BYTES || b.len() > FILE_BYTES {
        return true;
    }
    if a == b {
        return false;
    }
    let a = a.split_inclusive('\n').collect::<Vec<_>>();
    let b = b.split_inclusive('\n').collect::<Vec<_>>();
    let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let tail = a[same..]
        .iter()
        .rev()
        .zip(b[same..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let start = same.saturating_sub(3);
    let trim = tail.saturating_sub(3);
    let mut hunk = format!(
        "@@ -{} +{} @@\n",
        range(start, a.len() - start - trim),
        range(start, b.len() - start - trim)
    );
    for (prefix, lines) in [
        (' ', &a[start..same]),
        ('-', &a[same..a.len() - tail]),
        ('+', &b[same..b.len() - tail]),
        (' ', &a[a.len() - tail..a.len() - trim]),
    ] {
        for line in lines {
            hunk.push(prefix);
            hunk.push_str(line);
            if !line.ends_with('\n') {
                hunk.push_str("\n\\ No newline at end of file\n")
            }
            if hunk.len() > FILE_BYTES {
                return true;
            }
        }
    }
    out.push_str(&hunk);
    false
}
