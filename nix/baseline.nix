{inputs, ...}: {
  baseline = {
    formatters = {
      json.enable = true;
      just.enable = true;
      yaml.enable = true;
    };
    rust = {
      enable = true;
      dynamicDerivations.enable = true;
      deny.settings = {
        licenses.allow = [
          "Apache-2.0"
          "BSD-2-Clause"
          "BSD-3-Clause"
          "CDLA-Permissive-2.0"
          "ISC"
          "MIT"
          "Unicode-3.0"
        ];
        sources.allow-git = ["https://github.com/ominit/baseline"];
      };
    };
  };

  perSystem = {
    baseline,
    pkgs,
    ...
  }: {
    baseline.rust.tests = {
      nix-relay-eval.env.NIX_LANG_TESTS = "${pkgs.nixVersions.git.src}/tests/functional/lang";
      nix-relay-perf = {
        env.NIXPKGS = inputs.nixpkgs.outPath;
        perf = true;
      };
    };

    packages = {
      inherit (baseline.crates) nix-relay-server nix-relay-worker nixr;
      default = baseline.crates.nixr;
    };
  };
}
