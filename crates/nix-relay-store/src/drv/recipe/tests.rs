use super::*;

fn recipe(arg: &str) -> String {
    let derivation = Derivation {
        args: vec![arg.as_bytes().to_vec()],
        ..Derivation::default()
    };
    derivation.recipe()
}

#[test]
fn new_sources_and_versions_keep_the_recipe() {
    for (old, new) in [
        (
            "/nix/store/kdfjzy4rnqm7mmw0w8a46rsamflw5lfx-b-1.0/bin",
            "/nix/store/11rln2p1mv0mrnp5hw11rncw58wzi3l9-b-1.12.3/bin",
        ),
        ("serde@1.0.230 lib", "serde@1.0.231 lib"),
        ("metadata 007d328c09ea0b97", "metadata a81c0f5e44d2b390"),
        (
            "/14d9zys7vb12wys54f5jvlygzb6bsvswaqvvq9hikx8qjnbzw5jz.tar",
            "/1rz4g4znpzjwh1xymhjpm42vipw92pr73vdgl6xs1hycac8kf2n9.tar",
        ),
    ] {
        assert_eq!(recipe(old), recipe(new), "{old}");
    }
}

#[test]
fn other_settings_change_the_recipe() {
    for (one, other) in [
        ("opt_level=0", "opt_level=3"),
        ("--lib", "--tests"),
        ("profile test-b26d2b62", "profile release-1c1c05d9"),
        ("serde-1.0", "syn-1.0"),
        ("a.tar", "a.zip"),
    ] {
        assert_ne!(recipe(one), recipe(other), "{one}");
    }
}
