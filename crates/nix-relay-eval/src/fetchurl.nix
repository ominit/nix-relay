{
  # deadnix: skip
  system ? "",
  url,
  name ? builtins.baseNameOf (builtins.toString url),
  executable ? false,
  unpack ? false,
  impure ? false,
  hash ? "",
  sha256 ? "",
  sha512 ? "",
  sha1 ? "",
  md5 ? "",
  outputHashAlgo ?
    if hash != ""
    then ""
    else if sha512 != ""
    then "sha512"
    else if sha1 != ""
    then "sha1"
    else if md5 != ""
    then "md5"
    else "sha256",
  outputHash ?
    builtins.foldl' (chosen: value:
      if chosen == ""
      then value
      else chosen) "" [hash sha512 sha1 md5 sha256],
}: let
  integrity =
    if impure
    then {__impure = true;}
    else {inherit outputHash outputHashAlgo;};
  attrs = {
    system = "builtin";
    inherit url name unpack executable;
    urls = [url];
    builder = "builtin:fetchurl";
    preferLocalBuild = true;
    outputHashMode =
      if executable || unpack
      then "recursive"
      else "flat";
    impureEnvVars = map (scheme: scheme + "_proxy") ["http" "https" "ftp" "all" "no"];
  };
in
  derivation (integrity // attrs)
