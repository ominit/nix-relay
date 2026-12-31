use std::{cell::RefCell, rc::Rc};

use crate::{
    Bump,
    eval::{Eval, Settings},
    store::Store,
};

const REV: &str = "0123456789012345678901234567890123456789";
const GONE: &str = "/nix/store/00000000000000000000000000000000-source";

fn evaluate(expr: &str) -> (Vec<bool>, String) {
    let asked = Rc::new(RefCell::new(Vec::new()));
    let arena = Bump::new();
    let settings = Settings {
        system: String::new(),
        pure: true,
        pipe_operators: false,
        home: None,
        search_path: Vec::new(),
        log: Box::new(|_| ()),
        ask_nix: {
            let asked = asked.clone();
            Box::new(move |question| {
                asked.borrow_mut().push(question.pinned);
                Ok(format!(
                    r#"{{"path":"{GONE}","attrs":{{"narHash":"sha256-known"}}}}"#
                ))
            })
        },
        created: Box::new(|_, _| ()),
    };
    let eval = Eval::new(&arena, settings, Store::default()).unwrap();
    let value = eval.eval_text(expr.as_bytes(), b"/").unwrap();
    let shown = eval.print(value, true).unwrap();
    let asked = asked.borrow().clone();
    (asked, shown)
}

#[test]
fn a_pinned_source_that_is_gone_is_fetched_again_only_for_its_files() {
    let fetch = format!(r#"builtins.fetchGit {{ url = "https://example.org"; rev = "{REV}"; }}"#);
    assert_eq!(
        evaluate(&format!("({fetch}).narHash")),
        (vec![true], "\"sha256-known\"".to_owned())
    );
    assert_eq!(
        evaluate(&format!("({fetch}).outPath")),
        (vec![true, false], format!("\"{GONE}\""))
    );
}

#[test]
fn a_source_that_can_change_is_not_pinned() {
    for argument in [
        r#"{ url = "https://example.org"; ref = "main"; }"#.to_owned(),
        r#"{ url = "https://example.org"; rev = "main"; }"#.to_owned(),
        format!(r#"{{ type = "indirect"; id = "nixpkgs"; rev = "{REV}"; }}"#),
    ] {
        let (asked, _) = evaluate(&format!("(builtins.fetchTree {argument}).narHash"));
        assert_eq!(asked, [false], "{argument}");
    }
}
