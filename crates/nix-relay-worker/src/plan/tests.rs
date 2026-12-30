use std::path::Path;

use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

use super::{caches::Cache, *};
use crate::trust::Keys;

mod ahead;

#[derive(Default)]
struct Holding {
    paths: Vec<String>,
    asked: std::sync::Mutex<Vec<Vec<String>>>,
}

impl Locator for Holding {
    fn locate(&self, paths: Vec<String>) -> impl Future<Output = Vec<String>> + Send {
        if let Ok(mut asked) = self.asked.lock() {
            asked.push(paths.clone());
        }
        let held = paths
            .into_iter()
            .filter(|path| self.paths.contains(path))
            .collect();
        std::future::ready(held)
    }
}

fn wanted(outputs: &[&str]) -> InputOutputs {
    InputOutputs {
        outputs: outputs.iter().map(|&output| output.to_owned()).collect(),
        dynamic: BTreeMap::new(),
    }
}

fn store_path(name: &str) -> String {
    format!("/nix/store/{:0>32}-{name}", name.replace('-', "0"))
}

fn out(name: &str) -> String {
    store_path(name)
}

fn planner(dir: &Path, urls: &[String]) -> Planner {
    let caches = urls
        .iter()
        .map(|url| Cache {
            url: url.clone(),
            trusted: true,
        })
        .collect();
    Planner::new(Caches::new(caches, Some(Keys::default()), dir).unwrap())
}

fn write_drv(dir: &Path, name: &str, inputs: &[(&str, &[&str])], env: &str) -> String {
    let path = store_path(&format!("{name}.drv"));
    let inputs: Vec<String> = inputs
        .iter()
        .map(|(input, outputs)| {
            let outputs: Vec<String> = outputs.iter().map(|o| format!("\"{o}\"")).collect();
            format!(
                "(\"{}\",[{}])",
                store_path(&format!("{input}.drv")),
                outputs.join(",")
            )
        })
        .collect();
    let contents = format!(
        "Derive([(\"dev\",\"{}\",\"\",\"\"),(\"out\",\"{}\",\"\",\"\")],[{}],[],\"x86_64-linux\",\"/bin/sh\",[],[{env}])",
        out(&format!("{name}-dev")),
        out(name),
        inputs.join(",")
    );
    std::fs::write(dir.join(path.trim_start_matches("/nix/store/")), contents).unwrap();
    path
}

async fn cache(available: &[String]) -> String {
    cache_with_traces(available, HashMap::new()).await
}

async fn cache_with_traces(available: &[String], traces: HashMap<String, String>) -> String {
    let traces = Arc::new(traces);
    let hashes: Arc<HashSet<String>> = Arc::new(
        available
            .iter()
            .map(|path| {
                path.trim_start_matches("/nix/store/")
                    .get(..32)
                    .unwrap()
                    .to_owned()
            })
            .collect(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let hashes = hashes.clone();
            let traces = traces.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(request)) = lines.next_line().await {
                    while let Ok(Some(header)) = lines.next_line().await {
                        if header.is_empty() {
                            break;
                        }
                    }
                    let target = request
                        .split_whitespace()
                        .nth(1)
                        .and_then(|p| p.strip_prefix('/'))
                        .unwrap_or_default();
                    let body = traces.get(target).cloned().unwrap_or_default();
                    let hash = target.strip_suffix(".narinfo").unwrap_or_default();
                    let status = if hashes.contains(hash) || !body.is_empty() {
                        "200 OK"
                    } else {
                        "404 Not Found"
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    if write.write_all(response.as_bytes()).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    format!("http://{addr}")
}

fn names(plan: &Plan) -> Vec<String> {
    plan.derivations
        .iter()
        .map(|d| {
            let (_, name) = d.drv.split_once('-').unwrap();
            name.trim_end_matches(".drv").to_owned()
        })
        .collect()
}

#[tokio::test]
async fn plans_only_what_no_cache_has_and_stops_at_cached_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    write_drv(d, "deep", &[], "");
    write_drv(d, "cached", &[("deep", &["out"])], "");
    write_drv(d, "lib", &[], "");
    let root = write_drv(d, "root", &[("cached", &["out"]), ("lib", &["dev"])], "");
    let root_drv = root.clone();

    let url = cache(&[out("cached")]).await;
    let planner = planner(d, &[url]);
    let plan = planner
        .plan(
            vec![(root, BTreeSet::from(["out".to_owned()]))],
            Known::default(),
            &Holding::default(),
        )
        .await
        .unwrap();

    assert_eq!(
        plan.outputs,
        BTreeMap::from([(
            "out".to_owned(),
            PlannedOutput {
                drv: root_drv,
                path: Some(out("root")),
            }
        )])
    );
    assert_eq!(names(&plan), vec!["lib", "root"]);
    assert_eq!(plan.available, vec![out("cached")]);
    let root = plan
        .derivations
        .iter()
        .find(|p| p.drv.ends_with("root.drv"))
        .unwrap();
    assert_eq!(
        root.inputs,
        BTreeMap::from([(store_path("lib.drv"), wanted(&["dev"]))])
    );
    assert!(root.known.is_empty());
    assert!(!root.resolve);
    let lib = plan
        .derivations
        .iter()
        .find(|p| p.drv.ends_with("lib.drv"))
        .unwrap();
    assert_eq!(
        lib.outputs,
        BTreeMap::from([
            ("dev".to_owned(), out("lib-dev")),
            ("out".to_owned(), out("lib"))
        ])
    );
}

#[tokio::test]
async fn a_cached_root_needs_no_builds() {
    let dir = tempfile::tempdir().unwrap();
    let root = write_drv(dir.path(), "root", &[], "");
    let url = cache(&[out("root")]).await;
    let plan = planner(dir.path(), &[url])
        .plan(
            vec![(root, BTreeSet::from(["out".to_owned()]))],
            Known::default(),
            &Holding::default(),
        )
        .await
        .unwrap();
    assert!(plan.derivations.is_empty());
}

#[tokio::test]
async fn a_missing_output_of_a_partly_cached_derivation_is_built() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    write_drv(d, "lib", &[], "");
    let root = write_drv(d, "root", &[("lib", &["out", "dev"])], "");
    let url = cache(&[out("lib")]).await;
    let plan = planner(dir.path(), &[url])
        .plan(
            vec![(root, BTreeSet::from(["out".to_owned()]))],
            Known::default(),
            &Holding::default(),
        )
        .await
        .unwrap();
    assert_eq!(names(&plan), vec!["lib", "root"]);
}

#[tokio::test]
async fn later_caches_are_checked_when_earlier_ones_miss() {
    let dir = tempfile::tempdir().unwrap();
    let root = write_drv(dir.path(), "root", &[], "");
    let empty = cache(&[]).await;
    let full = cache(&[out("root")]).await;
    let plan = planner(dir.path(), &[empty, full])
        .plan(
            vec![(root, BTreeSet::from(["out".to_owned()]))],
            Known::default(),
            &Holding::default(),
        )
        .await
        .unwrap();
    assert!(plan.derivations.is_empty());
}

#[tokio::test]
async fn a_located_output_stops_the_walk_one_wave_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    write_drv(d, "deep", &[], "");
    write_drv(d, "held", &[("deep", &["out"])], "");
    write_drv(d, "lib", &[], "");
    let root = write_drv(d, "root", &[("held", &["out"]), ("lib", &["out"])], "");
    let url = cache(&[]).await;
    let holding = Holding {
        paths: vec![out("held")],
        ..Holding::default()
    };
    let plan = planner(dir.path(), &[url])
        .plan(
            vec![(root, BTreeSet::from(["out".to_owned()]))],
            Known::default(),
            &holding,
        )
        .await
        .unwrap();
    assert_eq!(names(&plan), vec!["lib", "root"]);
    assert_eq!(plan.available, vec![out("held")]);
    assert_eq!(
        holding.asked.into_inner().unwrap(),
        vec![vec![out("root")], vec![out("lib"), out("held")]]
    );
}

#[test]
fn cache_urls_keep_http_caches_once_and_only_trust_the_relay_and_marked_ones() {
    let urls = cache_urls(
        "http://cache.example.com:5000/",
        "http://cache.example.com:5000 https://cache.nixos.org/?priority=40 file:///tmp/cache http://localhost:8080?trusted=1",
    );
    let urls: Vec<(&str, bool)> = urls
        .iter()
        .map(|cache| (cache.url.as_str(), cache.trusted))
        .collect();
    assert_eq!(
        urls,
        vec![
            ("http://cache.example.com:5000", true),
            ("https://cache.nixos.org", false),
            ("http://localhost:8080", true),
        ]
    );
}

#[test]
fn roots_come_from_dry_run_json() {
    let json =
        r#"[{"drvPath":"/nix/store/x-b.drv","outputs":{"out":"/nix/store/y-b","dev":null}}]"#;
    assert_eq!(
        roots(json).unwrap(),
        vec![(
            "/nix/store/x-b.drv".to_owned(),
            BTreeSet::from(["dev".to_owned(), "out".to_owned()])
        )]
    );
}

fn store_drv(dir: &Path, name: &str, contents: &str) -> String {
    let path = store_path(&format!("{name}.drv"));
    std::fs::write(dir.join(path.trim_start_matches("/nix/store/")), contents).unwrap();
    path
}

fn floating(inputs: &str) -> String {
    format!(
        r#"DrvWithVersion("xp-dyn-drv",[("out","","r:sha256","")],[{inputs}],[],"x86_64-linux","/bin/sh",[],[])"#
    )
}

async fn trace(dir: &Path, drv: &str, inputs: &[Realised], output: &str) -> (String, String) {
    let resolved =
        nix_relay_store::drv::Derivation::read(&dir.join(drv.trim_start_matches("/nix/store/")))
            .await
            .unwrap()
            .resolve(drv, inputs)
            .unwrap();
    (
        format!(
            "build-trace-v2/{}/out.doi",
            resolved.path.trim_start_matches("/nix/store/")
        ),
        format!(
            r#"{{"outPath":"{}","signatures":[]}}"#,
            output.trim_start_matches("/nix/store/")
        ),
    )
}

fn realised(drv: &str, path: &str) -> Realised {
    Realised {
        drv: drv.to_owned(),
        output: "out".to_owned(),
        path: path.to_owned(),
    }
}

async fn plan(dir: &Path, url: String, root: &str) -> Plan {
    planner(dir, &[url])
        .plan(
            vec![(root.to_owned(), BTreeSet::from(["out".to_owned()]))],
            Known::default(),
            &Holding::default(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn content_addressed_outputs_are_found_through_the_build_trace() {
    let dir = tempfile::tempdir().unwrap();
    let dep = store_drv(dir.path(), "dep", &floating(""));
    let top = store_drv(
        dir.path(),
        "top",
        &floating(&format!(r#"("{dep}",["out"])"#)),
    );
    let dep_trace = trace(dir.path(), &dep, &[], &out("dep")).await;
    let top_trace = trace(
        dir.path(),
        &top,
        &[realised(&dep, &out("dep"))],
        &out("top"),
    )
    .await;

    let nothing = plan(dir.path(), cache(&[]).await, &top).await;
    assert_eq!(nothing.derivations.len(), 2);
    assert!(nothing.derivations.iter().all(|d| d.resolve));
    assert_eq!(nothing.outputs["out"].path, None);

    let url = cache_with_traces(&[out("dep")], HashMap::from([dep_trace.clone()])).await;
    let partial = plan(dir.path(), url, &top).await;
    let [only] = partial.derivations.as_slice() else {
        panic!("only top should be built: {partial:?}");
    };
    assert_eq!(only.drv, top);
    assert!(only.resolve);
    assert_eq!(only.known, vec![realised(&dep, &out("dep"))]);
    assert_eq!(partial.available, vec![out("dep")]);

    let url = cache_with_traces(&[out("top")], HashMap::from([dep_trace, top_trace])).await;
    let full = plan(dir.path(), url, &top).await;
    assert!(full.derivations.is_empty());
    assert_eq!(full.outputs["out"].path, Some(out("top")));
}

#[tokio::test]
async fn a_known_dynamic_derivation_is_planned_along_with_its_dependent() {
    let dir = tempfile::tempdir().unwrap();
    let maker = store_drv(dir.path(), "maker", &floating(""));
    let made = store_drv(dir.path(), "made", &floating(""));
    let top = store_drv(
        dir.path(),
        "top",
        &floating(&format!(r#"("{maker}",([],[("out",["out"])]))"#)),
    );

    let unknown = plan(dir.path(), cache(&[]).await, &top).await;
    let drvs: Vec<&String> = unknown.derivations.iter().map(|d| &d.drv).collect();
    assert_eq!(drvs, vec![&top, &maker]);

    let (request, _) = trace(dir.path(), &maker, &[], "").await;
    let body = format!(
        r#"{{"outPath":"{}","signatures":[]}}"#,
        made.trim_start_matches("/nix/store/")
    );
    let url = cache_with_traces(&[], HashMap::from([(request, body)])).await;
    let known = plan(dir.path(), url, &top).await;
    let drvs: BTreeSet<&String> = known.derivations.iter().map(|d| &d.drv).collect();
    assert_eq!(drvs, BTreeSet::from([&made, &top]));
}

#[tokio::test]
async fn an_impure_output_is_built_even_if_a_cache_has_a_trace_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let contents = floating("").replace(r#""r:sha256","""#, r#""r:sha256","impure""#);
    let root = store_drv(dir.path(), "root", &contents);
    let found = trace(dir.path(), &root, &[], &out("root")).await;
    let url = cache_with_traces(&[out("root")], HashMap::from([found])).await;
    let plan = plan(dir.path(), url, &root).await;
    assert_eq!(plan.derivations.len(), 1);
    assert_eq!(plan.outputs["out"].path, None);
    assert_eq!(
        plan.derivations[0].features,
        vec!["ca-derivations", "impure-derivations"]
    );
}

#[tokio::test]
async fn experimental_derivations_only_go_to_workers_that_support_them() {
    let dir = tempfile::tempdir().unwrap();
    let maker = store_drv(dir.path(), "maker", &floating(""));
    let user = store_drv(
        dir.path(),
        "user",
        &floating(&format!(r#"("{maker}",([],[("out",["out"])]))"#)),
    );
    let top = store_drv(
        dir.path(),
        "top",
        &floating(&format!(r#"("{user}",["out"])"#)),
    );
    let plan = plan(dir.path(), cache(&[]).await, &top).await;
    let features = |drv: &str| {
        let planned = plan.derivations.iter().find(|d| d.drv == drv).unwrap();
        planned.features.clone()
    };
    assert_eq!(features(&maker), vec!["ca-derivations"]);
    assert_eq!(
        features(&user),
        vec!["ca-derivations", "dynamic-derivations"]
    );
    assert_eq!(features(&top), features(&user));
}

#[tokio::test]
async fn unsigned_traces_only_count_from_trusted_caches() {
    let dir = tempfile::tempdir().unwrap();
    let root = store_drv(dir.path(), "root", &floating(""));
    let found = trace(dir.path(), &root, &[], &out("root")).await;
    let url = cache_with_traces(&[out("root")], HashMap::from([found])).await;
    for trusted in [true, false] {
        let caches = vec![Cache {
            url: url.clone(),
            trusted,
        }];
        let caches = Caches::new(caches, Some(Keys::default()), dir.path()).unwrap();
        let plan = Planner::new(caches)
            .plan(
                vec![(root.clone(), BTreeSet::from(["out".to_owned()]))],
                Known::default(),
                &Holding::default(),
            )
            .await
            .unwrap();
        assert_eq!(plan.derivations.is_empty(), trusted);
    }
}

#[tokio::test]
async fn a_trace_that_leaves_the_store_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let root = store_drv(dir.path(), "root", &floating(""));
    let found = trace(dir.path(), &root, &[], "../../etc/passwd").await;
    let url = cache_with_traces(&[], HashMap::from([found])).await;
    let plan = plan(dir.path(), url, &root).await;
    assert_eq!(plan.outputs["out"].path, None);
}

struct Sharing {
    file: std::path::PathBuf,
    contents: String,
}

impl Locator for Sharing {
    fn locate(&self, paths: Vec<String>) -> impl Future<Output = Vec<String>> + Send {
        let found = paths
            .into_iter()
            .filter(|path| self.file.ends_with(path.trim_start_matches("/nix/store/")))
            .inspect(|_| std::fs::write(&self.file, &self.contents).unwrap())
            .collect();
        std::future::ready(found)
    }
}

#[tokio::test]
async fn a_made_derivation_found_on_another_machine_is_planned() {
    let dir = tempfile::tempdir().unwrap();
    let maker = store_drv(dir.path(), "maker", &floating(""));
    let made = store_path("made.drv");
    let top = store_drv(
        dir.path(),
        "top",
        &floating(&format!(r#"("{maker}",([],[("out",["out"])]))"#)),
    );
    let found = trace(dir.path(), &maker, &[], &made).await;
    let url = cache_with_traces(&[], HashMap::from([found])).await;
    let sharing = Sharing {
        file: dir.path().join(made.trim_start_matches("/nix/store/")),
        contents: floating(""),
    };
    let plan = planner(dir.path(), &[url])
        .plan(
            vec![(top.clone(), BTreeSet::from(["out".to_owned()]))],
            Known::default(),
            &sharing,
        )
        .await
        .unwrap();
    let drvs: BTreeSet<&String> = plan.derivations.iter().map(|d| &d.drv).collect();
    assert_eq!(drvs, BTreeSet::from([&made, &top]));
}

#[tokio::test]
async fn a_cache_has_an_output_when_it_has_the_trace_and_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let drv = store_path("floating.drv");
    let trace = format!(
        "build-trace-v2/{}/out.doi",
        drv.trim_start_matches("/nix/store/")
    );
    let entry = |path: &str| {
        let name = path.trim_start_matches("/nix/store/");
        HashMap::from([(trace.clone(), format!(r#"{{"outPath":"{name}"}}"#))])
    };
    let outputs = ["out".to_owned()];
    for (held, traces, has) in [
        (vec![], entry(&out("old")), false),
        (vec![out("old")], entry(&out("old")), true),
        (vec![out("old")], HashMap::new(), false),
    ] {
        let url = cache_with_traces(&held, traces).await;
        let caches = planner(dir.path(), &[url]).caches;
        assert_eq!(caches.has_outputs(&drv, &outputs).await, has);
    }
}
