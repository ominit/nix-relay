use serde_json::json;

use super::locked_paths;

const HASH: &str = "sha256-NxW4dvb9hbBje56jymYsBWiG0ychvcbDJknuLDnO7zE=";
const PATH: &str = "/nix/store/5q9z4gxizaxcifgzyvg7nzccqi2chxm5-source";

#[test]
fn locked_inputs_are_found_by_the_hash_in_the_lock_file() {
    let lock = json!({
        "nodes": {
            "root": {"inputs": {"dep": "dep"}},
            "dep": {"locked": {"type": "github", "narHash": HASH}},
            "not-sent": {
                "locked": {
                    "type": "github",
                    "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
                },
            },
            "relative": {"locked": {"type": "path", "path": "./dep"}},
        },
    });
    assert_eq!(
        locked_paths(&lock, &[PATH.to_owned()]),
        [(HASH.to_owned(), PATH.to_owned())].into()
    );
}
