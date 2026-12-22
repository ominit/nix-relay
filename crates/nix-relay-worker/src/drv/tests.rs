use super::{aterm::parse, *};

const SIMPLE: &str = r#"Derive([("out","/nix/store/kdfjzy4rnqm7mmw0w8a46rsamflw5lfx-b","","")],[("/nix/store/11rln2p1mv0mrnp5hw11rncw58wzi3l9-a.drv",["out"])],[],"x86_64-linux","/bin/sh",["-c","echo b > $out"],[("builder","/bin/sh"),("name","b"),("out","/nix/store/kdfjzy4rnqm7mmw0w8a46rsamflw5lfx-b"),("system","x86_64-linux")])"#;

fn outputs(names: &[&str]) -> InputOutputs {
    InputOutputs {
        outputs: names.iter().map(|&name| name.to_owned()).collect(),
        dynamic: BTreeMap::new(),
    }
}

#[test]
fn parses_outputs_inputs_and_system() {
    let drv = parse(SIMPLE.as_bytes()).unwrap();
    assert_eq!(
        drv.static_outputs(),
        BTreeMap::from([(
            "out".to_owned(),
            "/nix/store/kdfjzy4rnqm7mmw0w8a46rsamflw5lfx-b".to_owned()
        )])
    );
    assert_eq!(
        drv.input_drvs,
        BTreeMap::from([(
            "/nix/store/11rln2p1mv0mrnp5hw11rncw58wzi3l9-a.drv".to_owned(),
            outputs(&["out"])
        )])
    );
    assert_eq!(drv.system, "x86_64-linux");
    assert_eq!(drv.env("name"), Some(b"b".as_slice()));
    assert!(!drv.needs_resolution());
}

#[test]
fn parses_nested_outputs_of_dynamic_inputs() {
    let input = r#"DrvWithVersion("xp-dyn-drv",[("out","","","")],[("/nix/store/a.drv.drv",(["dev"],[("out",["out","lib"])])),("/nix/store/b.drv",["out"])],[],"x86_64-linux","/bin/sh",[],[])"#;
    let drv = parse(input.as_bytes()).unwrap();
    assert_eq!(
        drv.input_drvs,
        BTreeMap::from([
            (
                "/nix/store/a.drv.drv".to_owned(),
                InputOutputs {
                    dynamic: BTreeMap::from([("out".to_owned(), outputs(&["lib", "out"]))]),
                    ..outputs(&["dev"])
                }
            ),
            ("/nix/store/b.drv".to_owned(), outputs(&["out"])),
        ])
    );
    assert!(drv.needs_resolution());
}

#[test]
fn unescapes_strings() {
    let input = r#"Derive([],[],[],"x86_64-linux","/bin/sh",[],[("script","line \"one\"\nline\ttwo \\ end")])"#;
    let drv = parse(input.as_bytes()).unwrap();
    assert_eq!(
        drv.env("script"),
        Some(b"line \"one\"\nline\ttwo \\ end".as_slice())
    );
    assert_eq!(aterm::unparse(&drv), input.as_bytes());
}

#[test]
fn reads_features_and_prefer_local_from_env() {
    let input = r#"Derive([],[],[],"x86_64-linux","/bin/sh",[],[("preferLocalBuild","1"),("requiredSystemFeatures","kvm big-parallel")])"#;
    let drv = parse(input.as_bytes()).unwrap();
    assert!(drv.prefer_local_build());
    assert_eq!(drv.required_features(), vec!["kvm", "big-parallel"]);
}

#[test]
fn reads_features_and_prefer_local_from_structured_attrs() {
    let input = r#"Derive([],[],[],"x86_64-linux","/bin/sh",[],[("__json","{\"preferLocalBuild\":true,\"requiredSystemFeatures\":[\"kvm\"]}")])"#;
    let drv = parse(input.as_bytes()).unwrap();
    assert!(drv.prefer_local_build());
    assert_eq!(drv.required_features(), vec!["kvm"]);
}

#[test]
fn rejects_unknown_formats_and_truncated_input() {
    assert!(parse(br#"DrvWithVersion("future",[],[])"#).is_err());
    assert!(parse(&SIMPLE.as_bytes()[..SIMPLE.len() - 1]).is_err());
}

#[test]
fn rejects_dynamic_inputs_nested_deep_enough_to_overflow_the_stack() {
    let nested = |depth| {
        let wanted = format!(
            r#"{}["out"]{}"#,
            r#"([],[("out","#.repeat(depth),
            ")])".repeat(depth)
        );
        format!(
            r#"DrvWithVersion("xp-dyn-drv",[],[("/nix/store/a.drv",{wanted})],[],"x86_64-linux","/bin/sh",[],[])"#
        )
    };
    assert!(parse(nested(3).as_bytes()).is_ok());
    assert!(parse(nested(100_000).as_bytes()).is_err());
}

#[tokio::test]
async fn only_regular_drv_files_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.drv");
    std::fs::write(&file, SIMPLE).unwrap();
    let other = dir.path().join("a");
    std::fs::write(&other, SIMPLE).unwrap();
    let link = dir.path().join("link.drv");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    assert!(Derivation::read(&file).await.is_ok());
    assert!(Derivation::read(&other).await.is_err());
    assert!(Derivation::read(&link).await.is_err());
}

#[tokio::test]
#[ignore = "needs nix and network access to evaluate nixpkgs"]
async fn parses_a_real_derivation_from_the_store() {
    let output = tokio::process::Command::new("nix")
        .args(["path-info", "--derivation", "nixpkgs#hello"])
        .output()
        .await
        .unwrap();
    assert!(output.status.success());
    let path = String::from_utf8(output.stdout).unwrap();
    let drv = Derivation::read(Path::new(path.trim())).await.unwrap();
    assert!(drv.outputs.contains_key("out"));
    assert!(!drv.input_drvs.is_empty());
}
