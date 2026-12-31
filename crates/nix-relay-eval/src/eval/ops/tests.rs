use crate::{
    Bump,
    eval::{Eval, Settings},
    store::Store,
};

#[test]
fn a_path_added_to_a_set_is_not_copied_to_the_store() {
    let arena = Bump::new();
    let settings = Settings {
        system: String::new(),
        pure: true,
        pipe_operators: false,
        home: None,
        search_path: Vec::new(),
        log: Box::new(|_| ()),
        ask_nix: Box::new(|_| Err("unexpected call to Nix".to_owned())),
        created: Box::new(|_, _| ()),
    };
    let eval = Eval::new(&arena, settings, Store::default()).unwrap();
    let show = |expr: &[u8]| {
        let value = eval.eval_text(expr, b"/")?;
        eval.print(value, true)
    };
    let shown = show(b"{ outPath = \"/out\"; } + /missing/vendor").unwrap();
    assert_eq!(shown, "\"/out/missing/vendor\"");
    assert!(show(b"\"/out\" + /missing/vendor").is_err());
}
