use super::*;

const KEYS: &str = "other-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY= test-1:6+SCEaxwfFhEMUtzChUBKrakTi911w69LIezHsaVWsg=";
const DRV: &str = "y2vav10zpiiqz592zp5bfn8mrchb40jc-signed.drv";
const TRACE: &str = r#"{"outPath":"lr0a6idgi3i06ppr9yq49p2b64lxk5gy-signed","signatures":[{"keyName":"test-1","sig":"XcFIAd0YYM13Q9PZEXHvexkrg/AiWe3pzI1zCNEH3+WPcp3CRiz0VBlksPBGLvXCV1Q8o1FpXwgUfP5waWSrCw=="}]}"#;

fn trace(json: &str) -> Trace {
    serde_json::from_str(json).unwrap()
}

#[test]
fn a_trace_signed_by_nix_is_trusted_only_for_what_was_signed() {
    let keys = Keys::parse(KEYS).unwrap();
    assert!(keys.trust(DRV, "out", &trace(TRACE)));
    assert!(!keys.trust(DRV, "dev", &trace(TRACE)));
    let moved = TRACE.replace("lr0a6idgi3i06", "lr0a6idgi3i07");
    assert!(!keys.trust(DRV, "out", &trace(&moved)));
    assert!(!Keys::default().trust(DRV, "out", &trace(TRACE)));
}

#[test]
fn signatures_can_be_written_as_text() {
    let text = TRACE
        .replace(r#"{"keyName":"test-1","sig":""#, r#""test-1:"#)
        .replace(r#""}]"#, r#""]"#);
    let keys = Keys::parse(KEYS).unwrap();
    assert!(keys.trust(DRV, "out", &trace(&text)));
}
