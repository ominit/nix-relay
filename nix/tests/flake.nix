{
  outputs = {self}: let
    system = "x86_64-linux";
    nonce = builtins.replaceStrings ["\n"] [""] (builtins.readFile ./nonce);
    mk = name: deps: extra:
      derivation ({
          inherit name system;
          builder = "/bin/sh";
          args = ["-c" "echo building ${name}; echo ${nonce} ${toString deps} > $out"];
        }
        // extra);
    leaf1 = mk "leaf1" [] {};
    leaf2 = mk "leaf2" [] {};
    leaf3 = mk "leaf3" [] {};
    leaf4 = mk "leaf4" [] {};
    mid = mk "mid" [leaf1 leaf2] {};
    top = mk "top" [mid leaf3 leaf4] {};
    broken = mk "broken" [leaf1] {args = ["-c" "echo about to fail; exit 3"];};
    killed = mk "killed" [] {args = ["-c" "exec >&- 2>&-; i=0; while [ $i -lt 9999999 ]; do i=$((i + 1)); done"];};
    gcInput = mk "gc-input" [] {};
    gate = mk "gate" [gcInput] {requiredSystemFeatures = ["gc-gate"];};
    gated = mk "gated" [gate] {};
    multi = mk "multi" [] {
      outputs = ["out" "dev" "lib"];
      args = ["-c" "echo ${nonce} > $out; echo dev > $dev; echo lib > $lib"];
    };
    floating = {
      __contentAddressed = true;
      outputHashMode = "recursive";
      outputHashAlgo = "sha256";
    };
    ca1 = mk "ca1" [] floating;
    ca2 = mk "ca2" [] floating;
    caTop = mk "ca-top" [ca1 ca2 leaf1] {};
    away = mk "away" [] (floating // {requiredSystemFeatures = ["gc-gate"];});
    awayTop = mk "away-top" [away] {};
    copyDrv = drv: "read -r drv < ${builtins.unsafeDiscardOutputDependency drv.drvPath}; printf %s \"$drv\" > $out";
    maker = mk "made.drv" [] (floating
      // {
        outputHashMode = "text";
        args = ["-c" (copyDrv caTop)];
      });
    dynamic = mk "dynamic" [(builtins.outputOf maker.outPath "out")] {};
    random = {args = ["-c" "read -r id < /proc/sys/kernel/random/uuid; echo $id > $out"];};
    awayOnly = {requiredSystemFeatures = ["gc-gate"];};
    flaky = mk "flaky" [] (floating // random // awayOnly);
    flakyTop = mk "flaky-top" [flaky] awayOnly;
    steady = mk "steady" [] (floating
      // {
        inherit nonce;
        args = ["-c" "echo steady > $out"];
      });
    cutoff = mk "cutoff" [] (floating // random // awayOnly // {input = steady;});
    cutoffTop = mk "cutoff-top" [cutoff] awayOnly;
    impure = mk "impure" [] (builtins.removeAttrs floating ["__contentAddressed"] // random // awayOnly // {__impure = true;});
    busy = mk "busy" [ca1] (awayOnly
      // {
        args = [
          "-c"
          ''
            echo ${nonce} ${ca1} > $out
            /coreutils/bin/dd if=/dev/zero of=data bs=64M count=2 conv=fsync
            /coreutils/bin/dd if=data of=/dev/null bs=1M iflag=direct
            read -r now _ < /proc/uptime
            end=$((''${now%.*} + 3))
            spin() { while read -r now _ < /proc/uptime && [ ''${now%.*} -lt $end ]; do :; done; }
            spin & spin; wait
          ''
        ];
      });
    endless = mk "endless" [] (awayOnly // {args = ["-c" "echo started; exec /coreutils/bin/sleep 86421"];});
    waiting = mk "waiting" [] awayOnly;
    imported = mk "imported" [] (awayOnly // {args = ["-c" "echo '\"imported ${nonce}\"' > $out"];});
    read = mk "read" [] (floating // awayOnly // {args = ["-c" "echo read ${nonce} > $out"];});
    imports = mk "imports" [(import imported) (builtins.replaceStrings ["\n"] [""] (builtins.readFile "${read}"))] {};
    rev = mk "rev" [] {args = ["-c" "echo ${self.dirtyRev or self.rev or "none"} > $out"];};
    fetched = mk "fetched" [
      "${builtins.fetchGit {
        url = "git://client/dep";
        rev = builtins.replaceStrings ["\n"] [""] (builtins.readFile ./dep-rev);
      }}"
    ] {};
  in {
    packages.${system} = {
      inherit top broken killed busy endless waiting gated multi rev caTop awayTop dynamic flakyTop cutoffTop impure fetched imports;
      default = top;
    };
  };
}
