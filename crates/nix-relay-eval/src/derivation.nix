attrs @ {
  outputs ? ["out"],
  ...
}: let
  strict = derivationStrict attrs;
  shared =
    attrs
    // builtins.listToAttrs all
    // {
      all = map (output: output.value) all;
      drvAttrs = attrs;
    };
  all =
    map (name: {
      inherit name;
      value =
        shared
        // {
          inherit (strict) drvPath;
          outPath = strict.${name};
          outputName = name;
          type = "derivation";
        };
    })
    outputs;
in
  (builtins.head all).value
