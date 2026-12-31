use super::*;

const DEP: &str = "/nix/store/96ns1c472hk7w8p1y6l70qmhmrizb4sk-dep.drv";
const DEP_DEV: &str = "/nix/store/f640y46dbpgc2zfjb52n1l6j74px619x-dep-dev";
const MAKER: &str = "/nix/store/2498a39x1cacpvy138sxgbiny1frw4n1-made.drv.drv";
const MADE: &str = "/nix/store/lhgj70drh3yir4cpk7lgn41a9adnmpdy-made.drv";
const MADE_DEV: &str = "/nix/store/6d55nxbd9xgav1l23f4zqxrjcmixjh3j-made-dev";

const TOP: &str = "/nix/store/nksndqm5pnk2cs9hw9adzz7vnpfncjvw-top.drv";
const TOP_ATERM: &str = r#"Derive([("out","","","")],[("/nix/store/96ns1c472hk7w8p1y6l70qmhmrizb4sk-dep.drv",["dev"])],[],"x86_64-linux","/bin/sh",["-c","echo /095gilicnj6k4ia29hsc0llr6bnaq3wn5dz0k6knwik7kqpcizji > $out"],[("builder","/bin/sh"),("name","top"),("out",""),("system","x86_64-linux")])"#;
const TOP_RESOLVED: &str = r#"Derive([("out","/nix/store/rw6v5b76822l5kc0xx5xfv9ja635qh1x-top","","")],[],["/nix/store/f640y46dbpgc2zfjb52n1l6j74px619x-dep-dev"],"x86_64-linux","/bin/sh",["-c","echo /nix/store/f640y46dbpgc2zfjb52n1l6j74px619x-dep-dev > $out"],[("builder","/bin/sh"),("name","top"),("out","/nix/store/rw6v5b76822l5kc0xx5xfv9ja635qh1x-top"),("system","x86_64-linux")])"#;

const USER: &str = "/nix/store/1d4brk0vvmgrjah92qins077k53dvx9v-user.drv";
const USER_ATERM: &str = r#"DrvWithVersion("xp-dyn-drv",[("out","","r:sha256","")],[("/nix/store/2498a39x1cacpvy138sxgbiny1frw4n1-made.drv.drv",([],[("out",["dev"])]))],[],"x86_64-linux","/bin/sh",["-c","echo /0ykhcpzmp5njagjdnz998cxpbnhwnz1s80x93xv0z84r8qiy8bfw > $out"],[("builder","/bin/sh"),("name","user"),("out","/1rz4g4znpzjwh1xymhjpm42vipw92pr73vdgl6xs1hycac8kf2n9"),("outputHashAlgo","sha256"),("outputHashMode","recursive"),("system","x86_64-linux")])"#;

fn realised(drv: &str, output: &str, path: &str) -> Realised {
    Realised {
        drv: drv.to_owned(),
        output: output.to_owned(),
        path: path.to_owned(),
    }
}

#[test]
fn a_dependent_of_a_content_addressed_output_resolves_like_nix_does_it() {
    let drv = Derivation::parse(TOP_ATERM.as_bytes()).unwrap();
    assert!(drv.needs_resolution());
    let resolved = drv.resolve(TOP, &[realised(DEP, "dev", DEP_DEV)]).unwrap();
    assert_eq!(String::from_utf8(resolved.contents).unwrap(), TOP_RESOLVED);
    assert_eq!(
        resolved.path,
        "/nix/store/8q6yjxb76a7fhxc6l2vlw1484457gr8w-top.drv"
    );
    assert_eq!(
        resolved.outputs,
        BTreeMap::from([(
            "out".to_owned(),
            "/nix/store/rw6v5b76822l5kc0xx5xfv9ja635qh1x-top".to_owned()
        )])
    );
    assert_eq!(resolved.references, BTreeSet::from([DEP_DEV.to_owned()]));
}

#[test]
fn a_dependent_of_a_dynamic_output_resolves_like_nix_does_it() {
    let drv = Derivation::parse(USER_ATERM.as_bytes()).unwrap();
    let resolved = drv
        .resolve(
            USER,
            &[
                realised(MAKER, "out", MADE),
                realised(MADE, "dev", MADE_DEV),
            ],
        )
        .unwrap();
    assert_eq!(
        resolved.path,
        "/nix/store/g4wvzklawbhm1w0lb7xm6zyczkqlay0j-user.drv"
    );
    assert_eq!(resolved.references, BTreeSet::from([MADE_DEV.to_owned()]));
    assert!(resolved.outputs.is_empty());
}

#[test]
fn resolving_needs_every_input() {
    let drv = Derivation::parse(USER_ATERM.as_bytes()).unwrap();
    assert!(drv.resolve(USER, &[realised(MAKER, "out", MADE)]).is_err());
}
