use baseline_perf::section;
use nix_relay_eval::{
    Bump,
    eval::{Eval, Settings},
    store::Store,
};

fn evaluate(expression: &str) -> Result<Option<String>, String> {
    let Ok(nixpkgs) = std::env::var("NIXPKGS") else {
        return Ok(None);
    };
    let expression = format!("let nixpkgs = {nixpkgs}; in {expression}");
    let thread = std::thread::Builder::new().stack_size(1 << 30);
    let evaluation = thread.spawn(move || {
        let arena = Bump::new();
        let settings = Settings {
            system: "x86_64-linux".to_owned(),
            pure: true,
            pipe_operators: false,
            home: None,
            search_path: Vec::new(),
            log: Box::new(|_| ()),
            ask_nix: Box::new(|_| Err("Nix is not available".to_owned())),
            created: Box::new(|_, _| ()),
        };
        section(|| {
            let eval = Eval::new(&arena, settings, Store::default())?;
            let value = eval.eval_text(expression.as_bytes(), b"/");
            value.and_then(|value| eval.print(value, true))
        })
        .map_err(|error| error.to_string())
    });
    let evaluation = evaluation.map_err(|error| error.to_string())?;
    match evaluation.join() {
        Ok(shown) => shown.map(Some),
        Err(_panic) => Err("the evaluation panicked".to_owned()),
    }
}

#[test]
fn evaluate_ten_packages() {
    let evaluated = evaluate(
        r#"let pkgs = import nixpkgs { system = "x86_64-linux"; config = { }; overlays = [ ]; };
        in map (name: pkgs.${name}.drvPath) [
          "ffmpeg" "firefox" "gimp" "git" "llvm" "nix" "python3" "qemu" "rustc" "vim"
        ]"#,
    );
    if let Some(shown) = evaluated.unwrap() {
        assert_eq!(shown.matches(".drv\"").count(), 10);
    }
}

#[test]
fn evaluate_a_desktop_system() {
    let evaluated = evaluate(
        r#"(import "${nixpkgs}/nixos/lib/eval-config.nix" {
          system = "x86_64-linux";
          modules = [{
            boot.loader.grub.device = "nodev";
            fileSystems."/" = { device = "/dev/disk"; fsType = "ext4"; };
            services.desktopManager.plasma6.enable = true;
            services.openssh.enable = true;
            services.xserver.enable = true;
            system.stateVersion = "26.05";
          }];
        }).config.system.build.toplevel.drvPath"#,
    );
    if let Some(shown) = evaluated.unwrap() {
        assert!(shown.ends_with(".drv\""));
    }
}
