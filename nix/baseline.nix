{
  baseline = {
    formatters = {
      json.enable = true;
      just.enable = true;
      yaml.enable = true;
    };
    rust = {
      enable = true;
      dynamicDerivations.enable = true;
      deny.settings.licenses.allow = [
        "Apache-2.0"
        "BSD-3-Clause"
        "CDLA-Permissive-2.0"
        "ISC"
        "MIT"
        "Unicode-3.0"
      ];
    };
  };

  perSystem = {baseline, ...}: {
    packages = {
      inherit (baseline.crates) nix-relay-server nix-relay-worker nixr;
      default = baseline.crates.nixr;
    };
  };
}
