{
  perSystem = {pkgs, ...}: {
    baseline.devShell.packages = with pkgs; [
      cargo-edit
      cargo-msrv
      cargo-watch
      cargo-deny
    ];
  };
}
