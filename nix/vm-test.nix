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
        flake-registry = "";
        trusted-public-keys = lib.mkForce [cachePublicKey];
      };
      nix.extraOptions = "experimental-features = nix-command flakes ca-derivations dynamic-derivations impure-derivations";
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
    worker = {lib, ...}: {
      imports = [common];
      nix.settings.substituters = lib.mkForce ["http://cachehost:5000"];
      nix.package = (import nixpkgsWithBuildTimings {inherit (pkgs.stdenv.hostPlatform) system;}).nixVersions.git;
      system.tools.nixos-rebuild.enable = false;
      services.nix-relay.worker = {
        enable = true;
        fallback = false;
      };
    };
  in {
    checks.vm = pkgs.testers.runNixOSTest {
      name = "nix-relay";
      nodes = {
        cachehost = {
          imports = [worker];
          services.nix-relay.server = {
            enable = true;
            cacheUrl = "http://cachehost:5000";
            stateDir = "/persist/nix-relay";
          };
          services.harmonia.cache = {
            enable = true;
            signKeyPaths = [cacheSecretKey];
          };
        };

        builder = {
          imports = [worker];
          nix.settings = {
            system-features = ["gc-gate"];
            extra-sandbox-paths = ["/coreutils=${pkgs.coreutils}"];
          };
        };

        client = {lib, ...}: {
          imports = [common];
          nix.settings.substituters = lib.mkForce [];
          services.nix-relay.nixr.enable = true;
          environment.systemPackages = [pkgs.git];
        };
      };

      testScript = ''
        import json

        def wait_for_workers():
            cachehost.wait_for_unit("nix-relay-server.service")
            run = cachehost.succeed("systemctl show --property InvocationID --value nix-relay-server").strip()
            for worker in ["cachehost", "builder"]:
                cachehost.wait_until_succeeds(f"journalctl _SYSTEMD_INVOCATION_ID={run} | grep -q 'worker joined.*worker={worker}'")

        def measured_steps():
            lines = cachehost.succeed("cat /persist/nix-relay/measurements.jsonl").splitlines()
            return [record for record in map(json.loads, lines) if record["type"] == "step"]

        def seconds(duration):
            return duration["secs"] + duration["nanos"] / 1e9

        start_all()

        cachehost.wait_for_unit("harmonia.socket")
        wait_for_workers()

        client.wait_for_unit("multi-user.target")
        client.succeed(
            "mkdir -p /root/proj /root/inputs",
            "cp ${./tests/flake.nix} /root/proj/flake.nix",
            "cp ${./tests/inputs.nix} /root/inputs/flake.nix",
            "echo first > /root/proj/nonce",
        )

        with subtest("a build spreads over both workers and lands on the client"):
            out = client.succeed("cd /root/proj && nixr build .#top 2>&1")
            print(out)
            assert "uploading" in out, "the cache host should have asked for the flake source"
            assert "building 6 derivations" in out
            assert "on builder" in out and "on cachehost" in out, "both workers should have built something"
            client.succeed("grep -q '^first ' /root/proj/result")
            steps = measured_steps()
            assert len(steps) == 6, steps
            for step in steps:
                usage = step["usage"]
                assert seconds(usage["build"]) > 0 and usage["output_size"] > 0, step
                assert seconds(usage["cpu_user"]) + seconds(usage["cpu_system"]) > 0, step
                assert (seconds(usage["push"]) > 0) == (step["worker"] == "builder"), step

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

        with subtest("a step that Nix kills for closing its output is tried again"):
            out = client.fail("cd /root/proj && nixr build .#killed 2>&1")
            print(out)
            assert out.count("builder failed due to signal 9") == 3, out
            assert "killed.drv failed on" in out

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

        with subtest("a content-addressed output is fetched when only its input's derivation changed"):
            outputs = []
            for nonce in ["steady1", "steady2"]:
                client.succeed(f"cd /root/proj && echo {nonce} > nonce && rm -f result* && nixr build .#cutoffTop 2>&1")
                outputs.append(client.succeed("cat /root/proj/result").split())
                builder.wait_until_succeeds(f"nix-store --gc && ! test -e {outputs[-1][1]}")
            print(outputs)
            assert [output[0] for output in outputs] == ["steady1", "steady2"]
            assert outputs[0][1] == outputs[1][1]
            steps = [step for step in measured_steps() if step["key"] == "cutoff"]
            assert [step["usage"] is None for step in steps] == [False, True], steps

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

        with subtest("a build's use of the machine is sampled from its cgroup"):
            client.succeed("cd /root/proj && rm -f result && nixr build .#busy 2>&1")
            step = measured_steps()[-1]
            print(step)
            sampled = step["usage"]["sampled"]
            assert 500 < sampled["peak_millicores"] < 1500
            assert sampled["peak_memory"] > 64 * 1024 * 1024
            assert sampled["read"] >= 128 * 1024 * 1024
            assert sampled["written"] >= 128 * 1024 * 1024
            assert seconds(sampled["cpu_wait"]) > 1
            assert seconds(sampled["io_wait"]) > 0
            assert sampled["memory_wait"] is not None
            usage = step["usage"]
            own = 100 * (seconds(usage["cpu_user"]) + seconds(usage["cpu_system"])) / seconds(usage["build"])
            others = sampled["others_percent"] / (sampled["others_percent"] + own)
            assert seconds(sampled["slowed"]) < seconds(sampled["cpu_wait"]) * (others + 0.2)

        with subtest("what earlier builds used is still known after the relay restarts"):
            usage = measured_steps()[-1]["usage"]
            cachehost.succeed(
                "systemctl stop nix-relay-server",
                "chown -R 62345:62345 /persist/nix-relay",
                "systemd-tmpfiles --create",
                "systemctl start nix-relay-server",
            )
            wait_for_workers()
            client.succeed("cd /root/proj && echo sixth > nonce && rm -f result && nixr build --background .#busy 2>&1")
            step = measured_steps()[-1]
            print(step)
            assert step["key"] == "busy" and step["priority"] == "background"
            cpu = seconds(usage["cpu_user"]) + seconds(usage["cpu_system"])
            assert abs(step["millicores"] - 1000 * cpu / (seconds(usage["build"]) - seconds(usage["sampled"]["slowed"]))) <= 1
            assert seconds(step["time"]) > seconds(usage["fetch"]) + seconds(usage["push"])

        with subtest("other work on a machine is told apart from the build's own"):
            builder.succeed("systemd-run --unit other sh -c 'while :; do :; done'")
            builder.succeed("sleep 11")
            client.succeed("cd /root/proj && echo seventh > nonce && rm -f result && nixr build .#busy 2>&1")
            builder.succeed("systemctl stop other")
            step = measured_steps()[-1]
            print(step)
            assert step["outside"]["millicores"] > 700
            assert step["usage"]["sampled"]["others_percent"] > 20
            assert seconds(step["usage"]["sampled"]["slowed"]) > 1

        with subtest("a cancelled step runs on until another one needs its slot"):
            assert builder.succeed("nix config show max-jobs").strip() == "1"
            client.succeed("systemd-run --unit endless --working-directory /root/proj -E HOME=/root -E PATH=$PATH sh -c 'nixr build .#endless > /tmp/endless.log 2>&1'")
            client.wait_until_succeeds("grep -q started /tmp/endless.log")
            client.succeed("systemctl stop endless")
            cachehost.wait_until_succeeds("tail -n 1 /persist/nix-relay/measurements.jsonl | grep -q cancelled")
            builder.succeed("sleep 3; pgrep -f 'sleep 8642[1]'")
            client.succeed("cd /root/proj && rm -f result && timeout 60 nixr build .#waiting 2>&1")
            builder.wait_until_fails("pgrep -f 'sleep 8642[1]'")
            steps = {step["key"]: step["outcome"] for step in measured_steps()}
            assert steps["endless"] == "stopped" and steps["waiting"] == "succeeded", steps

        with subtest("an evaluation imports what other machines build for it"):
            out = client.succeed("cd /root/proj && echo sixth > nonce && rm -f result* && nixr build .#imports 2>&1")
            print(out)
            assert "building imported on builder" in out and "building read on builder" in out
            assert out.index("built read") < out.index("building imports")
            client.succeed("grep -q 'imported sixth read sixth' /root/proj/result")

        with subtest("a flake that fetches a git repository evaluates on the worker"):
            client.succeed(
                "git init -q /srv/dep && echo dep > /srv/dep/file",
                "cd /srv/dep && git add . && git -c user.name=t -c user.email=t@t commit -qm init",
                "git -C /srv/dep rev-parse HEAD > /root/proj/dep-rev",
                "systemd-run --unit git-daemon -E PATH=$PATH git daemon --export-all --base-path=/srv",
            )
            client.wait_for_open_port(9418)
            client.succeed("cd /root/proj && rm -f result && nixr build .#fetched 2>&1")

        with subtest("a flake input the worker cannot fetch is read from the store"):
            client.succeed(
                "cd /srv/dep && echo newer > file && git -c user.name=t -c user.email=t@t commit -qam newer",
                "nix flake archive /root/inputs",
                "systemctl stop git-daemon",
                "cd /root/inputs && nixr build 2>&1",
                "grep -q newer /root/inputs/result",
            )
            remembered = [worker.succeed("ls -A /var/cache/nix-relay-worker").split() for worker in [cachehost, builder]]
            assert any(remembered), "the worker that evaluated should have remembered what the input is"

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
