{self, ...}: {
  perSystem = {pkgs, ...}: let
    cachePublicKey = "cache.example.com-1:eIGQXcGQpc00x6/XFcyacLEUmC07u4RAEHt5Y8vdglo=";
    cacheSecretKey = pkgs.writeText "cache-key" "cache.example.com-1:9FhO0w+7HjZrhvmzT1VlAZw4OSAlFGTgC24Seg3tmPl4gZBdwZClzTTHr9cVzJpwsRSYLTu7hEAQe3ljy92CWg==";

    common = {
      config,
      lib,
      ...
    }: {
      imports = [self.nixosModules.default];
      nix.enable = true;
      nix.settings = {
        experimental-features = ["nix-command" "flakes" "ca-derivations" "dynamic-derivations" "impure-derivations"];
        flake-registry = "";
        substituters = lib.mkForce [];
        trusted-public-keys = lib.mkForce [cachePublicKey];
      };
      networking.firewall.enable = false;
      virtualisation.memorySize = 1024;
      # nixpkgs builds regInfo's path with baseNameOf, which keeps the /nix/store prefix
      # when the system depends on content-addressed outputs.
      systemd.services.register-nix-paths.script = lib.mkForce ''
        if [[ "$(cat /proc/cmdline)" =~ regInfo=/nix/.ro-store(/nix/store)?/([^ ]*) ]]; then
          ${config.nix.package}/bin/nix-store --load-db < "/nix/.ro-store/''${BASH_REMATCH[2]}"
        fi
      '';
      services.nix-relay.relay = "ws://cachehost:7375";
    };

    nixpkgsWithBuildTimings = builtins.fetchTree {
      type = "github";
      owner = "nixos";
      repo = "nixpkgs";
      rev = "cdaea047fcab9e534ffff5011e32872ec500665d";
      narHash = "sha256-2rvXFYkA23euPm2t5DRYd3QPDFRqZ29gRciOCJCUpuU=";
    };
    worker = {
      imports = [common];
      nix.package = (import nixpkgsWithBuildTimings {inherit (pkgs.stdenv.hostPlatform) system;}).nixVersions.git;
      system.tools.nixos-rebuild.enable = false;
      services.nix-relay.worker.enable = true;
    };
  in {
    checks.vm = pkgs.testers.runNixOSTest {
      name = "nix-relay";
      nodes = {
        cachehost = {
          imports = [worker];
          systemd.services.nix-relay-server.preStart = ''test -w "$STATE_DIRECTORY"'';
          services.nix-relay.server = {
            enable = true;
            cacheUrl = "http://cachehost:5000";
          };
          services.harmonia.cache = {
            enable = true;
            signKeyPaths = [cacheSecretKey];
          };
        };

        builder = {
          imports = [worker];
          nix.settings.system-features = ["gc-gate"];
        };

        client = {
          imports = [common];
          services.nix-relay.nixr.enable = true;
          environment.systemPackages = [pkgs.git];
        };
      };

      testScript = ''
        start_all()

        cachehost.wait_for_unit("harmonia.socket")
        cachehost.wait_for_unit("nix-relay-server.service")
        cachehost.wait_until_succeeds("journalctl -u nix-relay-server | grep -q 'worker joined.*worker=cachehost'")
        cachehost.wait_until_succeeds("journalctl -u nix-relay-server | grep -q 'worker joined.*worker=builder'")

        client.wait_for_unit("multi-user.target")
        client.succeed(
            "mkdir -p /root/proj",
            "cp ${./tests/flake.nix} /root/proj/flake.nix",
            "echo first > /root/proj/nonce",
        )

        with subtest("a build spreads over both workers and lands on the client"):
            out = client.succeed("cd /root/proj && nixr build .#top 2>&1")
            print(out)
            assert "uploading" in out, "the cache host should have asked for the flake source"
            assert "building 6 derivations" in out
            assert "on builder" in out and "on cachehost" in out, "both workers should have built something"
            client.succeed("grep -q '^first ' /root/proj/result")
            for worker, push in [(cachehost, "0ns"), (builder, "[1-9]")]:
                usage = f"built .*usage: Some.*build: [1-9].*push: {push}.*output_size: Some[(][1-9].*cpu_(user|system): Some[(][1-9]"
                worker.succeed(f"journalctl -u nix-relay-worker | grep -Eq '{usage}'")

        with subtest("outputs built by the builder are in the cache host's store"):
            top = client.succeed("readlink /root/proj/result").strip()
            cachehost.succeed(f"nix-store --check-validity {top}")
            cachehost.succeed(f"nix-store --check-validity $(nix-store -qR {top})")

        with subtest("a second build finds everything cached"):
            out = client.succeed("cd /root/proj && rm result && nixr build .#top 2>&1")
            print(out)
            assert "building" not in out
            client.succeed("test -e /root/proj/result")

        with subtest("a failing derivation fails the build"):
            out = client.fail("cd /root/proj && nixr build .#broken 2>&1")
            print(out)
            assert "about to fail" in out
            assert "broken.drv failed on" in out

        with subtest("garbage collection on the cache host keeps what a running build needs"):
            roots = "/nix/var/nix/gcroots/nix-relay/cachehost/builds"
            builder.succeed("systemctl stop nix-relay-worker")
            client.succeed("systemd-run --unit gated --working-directory /root/proj -E HOME=/root -E PATH=$PATH sh -c 'nixr build .#gated > /tmp/gated.log 2>&1; echo $? > /tmp/gated.status'")
            client.wait_until_succeeds("grep -q 'built gc-input' /tmp/gated.log")
            cachehost.succeed("systemctl restart nix-relay-worker")
            cachehost.wait_until_succeeds(f"ls {roots}/*/*-gate.drv")
            cachehost.succeed("nix-store --gc")
            builder.succeed("systemctl start nix-relay-worker")
            client.wait_until_succeeds("test -e /tmp/gated.status")
            print(client.succeed("cat /tmp/gated.log"))
            client.succeed("test $(cat /tmp/gated.status) = 0")
            client.succeed("grep -q '^first ' /root/proj/result")
            cachehost.wait_until_succeeds(f"test -z \"$(ls -A {roots})\"")

        with subtest("outputs and result links match a local nix build"):
            client.succeed("cd /root/proj && rm -f result* && nixr build .#multi")
            client.succeed("cd /root/proj && test -e result && ! test -e result-dev && ! test -e result-lib")
            client.succeed("cd /root/proj && rm -f result* && nixr build '.#multi^dev'")
            client.succeed("cd /root/proj && test -e result-dev && ! test -e result && ! test -e result-lib")
            local = client.succeed("cd /root/proj && nix eval --raw .#multi.dev.outPath").strip()
            assert client.succeed("readlink /root/proj/result-dev").strip() == local
            client.succeed("cd /root/proj && rm -f result* && nixr build '.#multi^*'")
            client.succeed("cd /root/proj && test -e result && test -e result-dev && test -e result-lib && rm -f result*")

        with subtest("outputs the client built itself are pushed instead of rebuilt"):
            client.succeed("cd /root/proj && echo second > nonce && nix build --no-link .#top")
            out = client.succeed("cd /root/proj && nixr build .#top 2>&1")
            print(out)
            assert "store paths the cache is missing" in out
            assert "building" not in out
            top = client.succeed("readlink /root/proj/result").strip()
            cachehost.succeed(f"nix-store --check-validity $(nix-store -qR {top})")

        with subtest("outputs a worker built outside the relay are pushed instead of rebuilt"):
            builder.succeed(
                "mkdir -p /root/proj",
                "cp ${./tests/flake.nix} /root/proj/flake.nix",
                "echo third > /root/proj/nonce",
                "cd /root/proj && nix build --no-link .#multi",
            )
            out = client.succeed("cd /root/proj && echo third > nonce && rm -f result* && nixr build .#multi 2>&1")
            print(out)
            assert "building" not in out
            assert "store paths the cache is missing" not in out
            client.succeed("grep -q '^third$' /root/proj/result")
            cachehost.succeed("journalctl -u nix-relay-server | grep -q 'found paths outside the caches'")

        with subtest("content-addressed derivations build and are found again"):
            out = client.succeed("cd /root/proj && echo fourth > nonce && rm -f result* && nixr build .#caTop 2>&1")
            print(out)
            assert "building ca1 on" in out and "building ca-top on" in out
            client.succeed("grep -q '^fourth /nix/store/' /root/proj/result")
            ca_top = client.succeed("readlink /root/proj/result").strip()
            out = client.succeed("cd /root/proj && rm result && nixr build .#caTop 2>&1")
            print(out)
            assert "building" not in out
            assert client.succeed("readlink /root/proj/result").strip() == ca_top

        with subtest("a content-addressed output built away from the cache host is recorded there"):
            cachehost.succeed("systemctl stop nix-relay-worker")
            client.succeed("systemd-run --unit away --working-directory /root/proj -E HOME=/root -E PATH=$PATH sh -c 'nixr build .#awayTop > /tmp/away.log 2>&1; echo $? > /tmp/away.status'")
            cachehost.succeed("systemctl start nix-relay-worker")
            client.wait_until_succeeds("test -e /tmp/away.status")
            out = client.succeed("cat /tmp/away.log")
            print(out)
            client.succeed("test $(cat /tmp/away.status) = 0")
            assert "building away on builder" in out
            out = client.succeed("cd /root/proj && rm -f result && nixr build .#awayTop 2>&1")
            print(out)
            assert "building" not in out

        with subtest("a derivation made during the build is planned and built"):
            out = client.succeed("cd /root/proj && echo fifth > nonce && rm -f result* && nixr build .#dynamic 2>&1")
            print(out)
            assert "building made.drv on" in out
            assert "building ca1 on" in out and "building dynamic on" in out
            client.succeed("grep -q '^fifth /nix/store/' /root/proj/result")
            out = client.succeed("cd /root/proj && rm result && nixr build .#dynamic 2>&1")
            print(out)
            assert "building" not in out

        with subtest("an output that differs on every build can be rebuilt after it is collected"):
            client.succeed("cd /root/proj && rm -f result* && nixr build .#flakyTop")
            first = client.succeed("readlink /root/proj/result").strip()
            client.succeed("rm /root/proj/result")
            for machine in [client, builder, cachehost]:
                machine.wait_until_succeeds(f"nix-store --gc && ! test -e {first}")
            out = client.succeed("cd /root/proj && nixr build .#flakyTop 2>&1")
            print(out)
            assert "building flaky on builder" in out
            out = client.succeed("cd /root/proj && rm result && nixr build .#flakyTop 2>&1")
            print(out)
            assert "building" not in out

        with subtest("an impure derivation is built every time"):
            ids = []
            for _ in range(2):
                out = client.succeed("cd /root/proj && rm -f result && nixr build .#impure 2>&1")
                assert "building impure on builder" in out, out
                ids.append(client.succeed("cat /root/proj/result"))
            assert ids[0] != ids[1]

        with subtest("a flake that fetches a git repository evaluates on the worker"):
            client.succeed(
                "git init -q /srv/dep && echo dep > /srv/dep/file",
                "cd /srv/dep && git add . && git -c user.name=t -c user.email=t@t commit -qm init",
                "git -C /srv/dep rev-parse HEAD > /root/proj/dep-rev",
                "systemd-run --unit git-daemon -E PATH=$PATH git daemon --export-all --base-path=/srv",
            )
            client.wait_for_open_port(9418)
            client.succeed("cd /root/proj && rm -f result && nixr build .#fetched 2>&1")

        with subtest("a dirty git tree builds the same derivation as a local build"):
            client.succeed(
                "cd /root/proj && rm -f result && git init -q && git add . && git -c user.name=t -c user.email=t@t commit -qm init",
                "echo dirty > /root/proj/nonce",
            )
            out = client.succeed("cd /root/proj && nixr build .#rev 2>&1")
            print(out)
            local = client.succeed("cd /root/proj && nix eval --raw .#rev.outPath").strip()
            assert client.succeed("readlink /root/proj/result").strip() == local
            client.succeed("grep -q -- '-dirty$' /root/proj/result")
      '';
    };
  };
}
