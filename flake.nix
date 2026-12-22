{
  description = "nix-relay";

  outputs = inputs:
    inputs.baseline.lib.mkFlake {inherit inputs;} {
      systems = ["x86_64-linux"];
      imports = [./nix];
    };

  inputs = {
    baseline.url = "github:ominit/baseline";
    nixpkgs.follows = "baseline/nixpkgs";
  };
}
