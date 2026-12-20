//! Address threads by origin. T3 itself owns discovery, credentials and forwarding
//! for linked environments; every HTTP request still goes to our loopback MCP.
use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    environment: Option<String>,
    thread: String,
    pub writable: bool,
    /// Roster label, independent of the thread's name, cwd and routing.
    pub project_label: Option<String>,
    pub mode_blocked: bool,
}

impl Target {
    fn args(&self, mut args: Value) -> Value {
        args["threadId"] = json!(self.thread);
        if let Some(id) = &self.environment {
            args["environmentId"] = json!(id);
        }
        args
    }

    pub fn read(&self) -> Value {
        self.args(json!({"view":"messages","limit":4,"maxCharsPerItem":REPLY_MAX}))
    }

    fn message(&self, text: &str, order: Option<&str>) -> Value {
        let mut args = self.args(json!({"message":text, "mode":"queue"}));
        if let Some(id) = order {
            args["clientRequestId"] = json!(format!("owt:{id}"));
        }
        args
    }
}

struct Peer {
    id: String,
    name: String,
    writable: bool,
    max_mode: Option<u8>,
}

fn mode_rank(mode: &str) -> Option<u8> {
    match mode {
        "approval-required" => Some(1),
        "auto-accept-edits" => Some(2),
        "auto" => Some(3),
        "full-access" => Some(4),
        _ => None,
    }
}

fn peers(list: &Value) -> Vec<Peer> {
    let Some(local) = list["environmentId"].as_str() else {
        return vec![];
    };
    list["links"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|link| {
            let id = link["environmentId"].as_str()?;
            if id.trim().is_empty() || id == local || link["status"] != "reachable" {
                return None;
            }
            Some(Peer {
                id: id.into(),
                name: link["label"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(id)
                    .to_string(),
                writable: matches!(
                    link["access"].as_str(),
                    Some("approval-required" | "auto-accept-edits" | "auto" | "full-access")
                ),
                max_mode: link["access"].as_str().and_then(mode_rank),
            })
        })
        .collect()
}

// Keep existing local keys. No local id can collide with a remote key, even
// if an imported thread is named like one. Never infer a route from a key.
fn key(peer: Option<&Peer>, id: &str) -> String {
    match peer {
        Some(p) => format!("@{}:{}:{id}", p.id.len(), p.id),
        None if id.starts_with('@') => format!("@local:{id}"),
        None => id.into(),
    }
}

#[derive(Default)]
pub(super) struct Roster {
    pub targets: HashMap<String, Target>,
    pub rows: Vec<Row>,
    pub projects: HashMap<String, Project>,
}

impl Roster {
    fn add(
        &mut self,
        peer: Option<&Peer>,
        listed: &Value,
        projects: &HashMap<String, Project>,
        operate: bool,
    ) {
        let reported_modes: HashMap<_, _> = listed["threads"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| {
                Some((
                    row["threadId"].as_str()?,
                    mode_rank(row["runtimeMode"].as_str()?)?,
                ))
            })
            .collect();
        for mut row in rows(listed) {
            let addr = key(peer, &row.id);
            let mut project = projects.get(&row.project).cloned().unwrap_or_default();
            let writable = peer.is_none_or(|p| p.writable && operate);
            let mode_blocked = writable
                && peer
                    .and_then(|p| p.max_mode)
                    .zip(reported_modes.get(row.id.as_str()).copied())
                    .is_some_and(|(limit, mode)| mode > limit);
            let folder = project.root.as_deref().and_then(|path| {
                path.trim_end_matches(['/', '\\'])
                    .rsplit(['/', '\\'])
                    .next()
            });
            // T3 represents its unassigned threads with a scratch project.
            let scratch = project.name == "No project" && folder == Some("scratch");
            let project_label = if scratch || row.project.is_empty() {
                project.root = None;
                None
            } else if project.name.trim().is_empty() {
                folder.map(str::to_owned)
            } else {
                Some(project.name.clone())
            };
            if let Some(p) = peer {
                let name = if project.name.is_empty() {
                    "T3 Code"
                } else {
                    &project.name
                };
                project.name = format!("{} · {name}", p.name);
                // A remote folder is not a path on this computer.
                project.root = None;
            }
            row.project = key(peer, &row.project);
            self.projects.insert(row.project.clone(), project);
            let thread = std::mem::replace(&mut row.id, addr.clone());
            self.targets.insert(
                addr,
                Target {
                    thread,
                    environment: peer.map(|p| p.id.clone()),
                    writable,
                    project_label,
                    mode_blocked,
                },
            );
            self.rows.push(row);
        }
    }

    pub async fn poll(
        mcp: &mut Mcp,
        local: &Value,
        projects: &HashMap<String, Project>,
        max: usize,
        linked: bool,
        send_to: &[String],
    ) -> Self {
        let mut roster = Self::default();
        roster.add(None, local, projects, true);
        if !linked {
            return roster;
        }
        let Ok(list) = mcp.call("t3_environment_links", json!({})).await else {
            return roster;
        };
        let mut times = timestamps(local, None);
        for peer in peers(&list) {
            let args = list_args(max, Some(&peer.id));
            let Ok(listed) = mcp.call("t3_thread_list", args).await else {
                continue;
            };
            if listed["threads"].as_array().is_none_or(Vec::is_empty) {
                continue;
            }
            let projects = mcp
                .call(
                    "t3_project_list",
                    json!({"environmentId":peer.id,"limit":500}),
                )
                .await
                .map(|p| super::projects(&p))
                .unwrap_or_default();
            times.extend(timestamps(&listed, Some(&peer)));
            roster.add(Some(&peer), &listed, &projects, send_to.contains(&peer.id));
        }
        // T3 reports UTC timestamps. Apply one deck-wide limit after merging.
        roster
            .rows
            .sort_by(|a, b| times.get(&b.id).cmp(&times.get(&a.id)));
        roster
    }
}

fn timestamps(list: &Value, peer: Option<&Peer>) -> HashMap<String, String> {
    list["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some((
                key(peer, row["threadId"].as_str()?),
                row["updatedAt"].as_str()?.to_owned(),
            ))
        })
        .collect()
}

pub(super) fn list_args(max: usize, peer: Option<&str>) -> Value {
    // Filtering after a page of closed threads hid open threads further down.
    let mut args = json!({"allProjects":true,"settled":false,"snoozed":false,"includeSubagents":false,"limit":max});
    if let Some(id) = peer {
        args["environmentId"] = json!(id);
    }
    args
}

// Optional, supplied by the owner. Never request, refresh or log this credential.
pub(super) fn op_token(data: &Path) -> Option<String> {
    let path = data.join("t3-linked-token");
    let info = path.symlink_metadata().ok()?;
    if !info.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if info.permissions().mode() & 0o077 != 0 {
            return None;
        }
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let token = raw.trim();
    (!token.is_empty() && !token.contains(char::is_whitespace)).then(|| token.into())
}

pub(super) async fn dispatch(
    t3: &T3Home,
    data: &Path,
    cfg: &crate::config::T3,
    target: Option<&Target>,
    order: &Order,
) -> Result<(), String> {
    let target = target.ok_or("T3 thread no longer available")?;
    let Some(env) = &target.environment else {
        return send(t3, &target.thread, &order.text).await;
    };
    if !cfg.linked_environments || !cfg.send_to.contains(env) || !target.writable {
        return Err("T3 link is read-only".into());
    }
    if target.mode_blocked {
        return Err(MODE_NOTICE.into());
    }
    let mut client = Mcp {
        url: format!("{}/mcp", t3.origin),
        token: op_token(data).ok_or("T3 link permission missing")?,
        session: None,
        next: 0,
    };
    // Never fall back to a local thread or retry an ambiguous send.
    let links = client
        .call("t3_environment_links", json!({}))
        .await
        .map_err(|_| "T3 links unavailable")?;
    if !peers(&links).iter().any(|p| p.id == *env && p.writable) {
        return Err("T3 link unavailable or read-only".into());
    }
    let result = client
        .call(
            "t3_thread_send",
            target.message(&order.text, order.order.as_deref()),
        )
        .await
        .map_err(|err| {
            if matches!(err, CallError::ModeDenied) {
                MODE_NOTICE
            } else {
                "T3 linked send failed"
            }
        })?;
    if result["threadId"] != target.thread
        || !matches!(
            result["delivery"].as_str(),
            Some("started" | "queued" | "steered" | "restarted")
        )
    {
        return Err("T3 delivery not confirmed".into());
    }
    Ok(())
}

/// Why an order to a thread above its link's access was not sent, in
/// English; `super::words` has it in the deck's other languages.
pub(super) const MODE_NOTICE: &str = "T3 thread exceeds link access. Use Supervised in T3.";

#[cfg(test)]
mod tests {
    use super::*;
    fn listing() -> Value {
        json!({"environmentId":"local","links":[
            {"environmentId":"a","label":"A","access":"approval-required","status":"reachable"},
            {"environmentId":"b","label":"B","access":"read-only","status":"reachable"},
            {"environmentId":"c","status":"expired","access":"full-access"},
            {"environmentId":"local","status":"reachable","access":"full-access"}
        ]})
    }
    #[test]
    fn duplicate_thread_ids_address_distinct_origins() {
        let peers = peers(&listing());
        assert_eq!(peers.len(), 2);
        let mut r = Roster::default();
        let data = json!({"threads":[{"threadId":"same","projectId":"same"}]});
        for p in [None, Some(&peers[0]), Some(&peers[1])] {
            r.add(p, &data, &HashMap::new(), true);
        }
        assert_eq!(r.targets.len(), 3);
        assert_eq!(r.projects.len(), 3);
        assert!(r.targets["same"].read().get("environmentId").is_none());
        for p in &peers {
            let id = key(Some(p), "same");
            assert_ne!(id, key(None, &id));
            let t = &r.targets[&id];
            assert_eq!(t.writable, p.id == "a");
            for args in [
                list_args(12, Some(&p.id)),
                t.read(),
                t.message("test", Some("1")),
            ] {
                assert_eq!(args["environmentId"], p.id);
            }
            assert_eq!(t.message("test", Some("1"))["threadId"], "same");
        }
    }

    #[test]
    fn project_labels_distinguish_linked_workspaces_from_scratch() {
        let peer = &peers(&listing())[0];
        let data = json!({"threads":[
            {"threadId":"one","projectId":"atlas"},
            {"threadId":"two","projectId":"beacon"},
            {"threadId":"three","projectId":"scratch"},
        ]});
        let projects = super::super::projects(&json!({"projects":[
            {"id":"atlas","title":"Atlas","workspaceRoot":"/workspaces/atlas"},
            {"id":"beacon","title":"Beacon","workspaceRoot":"/workspaces/beacon"},
            {"id":"scratch","title":"No project","workspaceRoot":"/workspaces/.t3/scratch"}
        ]}));
        let mut r = Roster::default();
        r.add(Some(peer), &data, &projects, true);
        for (thread, expected) in [
            ("one", Some("Atlas")),
            ("two", Some("Beacon")),
            ("three", None),
        ] {
            let target = &r.targets[&key(Some(peer), thread)];
            assert_eq!(target.project_label.as_deref(), expected);
            assert_eq!(target.read()["environmentId"], peer.id);
        }
        assert!(r.projects.values().all(|project| project.root.is_none()));
        r.add(None, &data, &projects, true);
        assert_eq!(r.targets["three"].project_label, None);
        assert!(r.projects["scratch"].root.is_none());
    }

    #[test]
    fn higher_mode_threads_stay_in_the_roster_with_a_blocking_reason() {
        let peer = &peers(&listing())[0];
        let data = json!({"threads":[
            {"threadId":"one","runtimeMode":"full-access"},
            {"threadId":"two","runtimeMode":"approval-required"}
        ]});
        let mut r = Roster::default();
        r.add(Some(peer), &data, &HashMap::new(), true);
        assert_eq!(r.rows.len(), 2);
        assert!(r.targets[&key(Some(peer), "one")].mode_blocked);
        assert!(!r.targets[&key(Some(peer), "two")].mode_blocked);
    }

    #[tokio::test]
    async fn revoked_link_never_reaches_the_local_cli() {
        let t3 = T3Home {
            home: PathBuf::new(),
            bin: PathBuf::new(),
            origin: String::new(),
        };
        let mut cfg = crate::config::T3 {
            linked_environments: true,
            send_to: vec!["a".into()],
            ..Default::default()
        };
        let order = Order {
            thread: "same".into(),
            agent: AgentId("deck".into()),
            text: "test".into(),
            order: None,
        };
        let t = Target {
            thread: "same".into(),
            environment: Some("a".into()),
            writable: true,
            project_label: None,
            mode_blocked: false,
        };
        let absent = Path::new("not-a-token-directory");
        let blocked = Target {
            mode_blocked: true,
            ..t.clone()
        };
        assert_eq!(
            dispatch(&t3, absent, &cfg, Some(&blocked), &order)
                .await
                .unwrap_err(),
            MODE_NOTICE
        );
        assert_eq!(
            dispatch(&t3, absent, &cfg, Some(&t), &order)
                .await
                .unwrap_err(),
            "T3 link permission missing"
        );
        cfg.send_to.clear();
        assert_eq!(
            dispatch(&t3, absent, &cfg, Some(&t), &order)
                .await
                .unwrap_err(),
            "T3 link is read-only"
        );
        assert_eq!(
            dispatch(&t3, absent, &cfg, None, &order).await.unwrap_err(),
            "T3 thread no longer available"
        );
    }

    #[tokio::test]
    #[ignore = "read-only check against an explicitly selected local T3 with a linked peer"]
    async fn live_linked_roster() {
        let home = PathBuf::from(std::env::var("T3CODE_HOME").unwrap());
        let data = PathBuf::from(std::env::var("OWT_TEST_DATA").unwrap());
        let mut mcp = Mcp {
            url: format!("{}/mcp", origin(&home).unwrap()),
            token: std::fs::read_to_string(data.join("t3-token")).unwrap(),
            session: None,
            next: 0,
        };
        let local = mcp
            .call("t3_thread_list", list_args(12, None))
            .await
            .unwrap();
        let roster = Roster::poll(&mut mcp, &local, &HashMap::new(), 12, true, &[]).await;
        let remote = roster
            .targets
            .values()
            .filter(|t| t.environment.is_some())
            .count();
        eprintln!(
            "{} local + {} linked open threads",
            roster.rows.len() - remote,
            remote
        );
        assert!(remote > 0);
        assert!(roster
            .targets
            .values()
            .all(|t| t.environment.is_none() || !t.writable));
        let effects = Model::default().listed(&roster.rows, &roster.projects, 12);
        assert_eq!(effects.len(), roster.rows.len().min(12));
    }
    #[tokio::test]
    async fn dispatch_forwards_once_and_rechecks_link_before_sending() {
        use axum::{routing::post, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let count = Arc::new(AtomicUsize::new(0));
        let sent = count.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let t3 = T3Home {
            home: PathBuf::new(),
            bin: PathBuf::new(),
            origin: format!("http://{}", listener.local_addr().unwrap()),
        };
        let app=Router::new().route("/mcp",post(move |Json(body):Json<Value>| {
            let sent=sent.clone();
            async move {
                let call=&body["params"];
                let data=match call["name"].as_str(){
                    None=>json!({}),
                    Some("t3_environment_links") if sent.load(Ordering::Relaxed)==0=>listing(),
                    Some("t3_environment_links")=>json!({"environmentId":"local","links":[]}),
                    Some("t3_thread_send")=>{
                        assert_eq!(call["arguments"],json!({"environmentId":"a","threadId":"same","message":"test","mode":"queue","clientRequestId":"owt:123"}));
                        sent.fetch_add(1,Ordering::Relaxed);
                        json!({"threadId":"same","delivery":"queued"})
                    },
                    _=>panic!("unexpected tool"),
                };
                ([("mcp-session-id","fake")],Json(json!({"result":{"structuredContent":data}})))
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cfg = crate::config::T3 {
            linked_environments: true,
            send_to: vec!["a".into()],
            ..Default::default()
        };
        let order = Order {
            thread: "same".into(),
            agent: AgentId("deck".into()),
            text: "test".into(),
            order: Some("123".into()),
        };
        let t = Target {
            thread: "same".into(),
            environment: Some("a".into()),
            writable: true,
            project_label: None,
            mode_blocked: false,
        };
        let dir = std::env::temp_dir().join(format!("owt-t3-mock-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("t3-linked-token");
        write_private(&file, "fixture").unwrap();
        let first = dispatch(&t3, &dir, &cfg, Some(&t), &order).await;
        let second = dispatch(&t3, &dir, &cfg, Some(&t), &order).await;
        server.abort();
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert_eq!(first, Ok(()));
        assert_eq!(second, Err("T3 link unavailable or read-only".into()));
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }
}
