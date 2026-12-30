{
  inputs.dep = {
    url = "git://client/dep";
    flake = false;
  };
  outputs = {dep, ...}: {
    packages.x86_64-linux.default = derivation {
      name = "with-input";
      system = "x86_64-linux";
      builder = "/bin/sh";
      args = ["-c" "read -r line < ${dep}/file; echo $line ${dep.shortRev} > $out"];
    };
  };
}
