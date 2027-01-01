{self, ...}: {
  flake.nixosModules = rec {
    nix-relay = {
      config,
      lib,
      pkgs,
      utils,
      ...
    }: let
      cfg = config.services.nix-relay;
      packages = self.packages.${pkgs.stdenv.hostPlatform.system};
      stateInVarLib = lib.hasPrefix "/var/lib/" cfg.server.stateDir;
      nixrConfig = (pkgs.formats.toml {}).generate "nixr.toml" {inherit (cfg) relay;};
    in {
      options.services.nix-relay = {
        relay = lib.mkOption {
          type = lib.types.str;
          example = "ws://relay.example.com:7375";
          description = "WebSocket URL of the relay. The worker and nixr connect to it.";
        };

        server = {
          enable = lib.mkEnableOption "the nix-relay server";
          package = lib.mkOption {
            type = lib.types.package;
            default = packages.nix-relay-server;
            defaultText = lib.literalExpression "inputs.nix-relay.packages.\${pkgs.stdenv.hostPlatform.system}.nix-relay-server";
            description = "The nix-relay-server package to run.";
          };
          listen = lib.mkOption {
            type = lib.types.str;
            default = "[::]:7375";
            example = "0.0.0.0:7375";
            description = "Address and port the server listens on.";
          };
          cacheUrl = lib.mkOption {
            type = lib.types.str;
            example = "http://cache.example.com:5000";
            description = "HTTP binary cache that serves the cache host's store. Workers and nixr fetch built paths from it.";
          };
          stateDir = lib.mkOption {
            type = lib.types.path;
            default = "/var/lib/nix-relay";
            example = "/persist/nix-relay";
            description = "Directory for the server's build history and measurements. The server learns from them how long steps take, so keep the directory across reboots. It is created if it is missing.";
          };
        };

        worker = {
          enable = lib.mkEnableOption "a nix-relay worker";
          package = lib.mkOption {
            type = lib.types.package;
            default = packages.nix-relay-worker;
            defaultText = lib.literalExpression "inputs.nix-relay.packages.\${pkgs.stdenv.hostPlatform.system}.nix-relay-worker";
            description = "The nix-relay-worker package to run.";
          };
          fallback = lib.mkOption {
            type = lib.types.bool;
            default = true;
            description = "Whether to evaluate with Nix when nix-relay's own evaluator fails, and to build a path again when fetching it fails. Turn it off when testing, so those failures fail the build.";
          };
        };

        nixr = {
          enable = lib.mkEnableOption "nixr, the nix-relay client";
          package = lib.mkOption {
            type = lib.types.package;
            default = packages.nixr;
            defaultText = lib.literalExpression "inputs.nix-relay.packages.\${pkgs.stdenv.hostPlatform.system}.nixr";
            description = "The nixr package to wrap.";
          };
        };
      };

      config = lib.mkMerge [
        (lib.mkIf cfg.server.enable {
          users.users.nix-relay = {
            isSystemUser = true;
            group = "nix-relay";
          };
          users.groups.nix-relay = {};

          systemd.tmpfiles.settings.nix-relay = lib.mkIf (!stateInVarLib) {
            ${cfg.server.stateDir} = let
              owner = {
                user = "nix-relay";
                group = "nix-relay";
              };
            in {
              d = owner // {mode = "0700";};
              Z = owner;
            };
          };

          systemd.services.nix-relay-server = {
            description = "nix-relay server";
            wantedBy = ["multi-user.target"];
            wants = ["network-online.target"];
            after = ["network-online.target"];
            unitConfig.RequiresMountsFor = [cfg.server.stateDir];
            environment = lib.mkIf (!stateInVarLib) {STATE_DIRECTORY = cfg.server.stateDir;};
            serviceConfig = {
              ExecStart = utils.escapeSystemdExecArgs [
                (lib.getExe' cfg.server.package "nix-relay-server")
                "--listen"
                cfg.server.listen
                "--cache-url"
                cfg.server.cacheUrl
              ];
              DynamicUser = true;
              User = "nix-relay";
              StateDirectory = lib.mkIf stateInVarLib (lib.removePrefix "/var/lib/" cfg.server.stateDir);
              ReadWritePaths = lib.mkIf (!stateInVarLib) [cfg.server.stateDir];
              Restart = "always";
              RestartSec = 5;
            };
          };
        })

        (lib.mkIf cfg.worker.enable {
          nix.settings.use-cgroups = lib.mkDefault true;
          nix.extraOptions = lib.mkIf config.nix.settings.use-cgroups (lib.mkAfter "extra-experimental-features = cgroups");

          systemd.services.nix-daemon.serviceConfig.Delegate = lib.mkIf config.nix.settings.use-cgroups (lib.mkDefault "memory io");

          systemd.services.nix-relay-worker = {
            description = "nix-relay worker";
            wantedBy = ["multi-user.target"];
            wants = ["network-online.target"];
            after = ["network-online.target"];
            path = [config.nix.package pkgs.gitMinimal];
            serviceConfig = {
              ExecStart = utils.escapeSystemdExecArgs ([
                  (lib.getExe' cfg.worker.package "nix-relay-worker")
                  "--relay"
                  cfg.relay
                ]
                ++ lib.optional (!cfg.worker.fallback) "--no-fallback");
              CacheDirectory = "nix-relay-worker";
              Restart = "always";
              RestartSec = 5;
            };
          };
        })

        (lib.mkIf cfg.nixr.enable {
          environment.systemPackages = [
            (pkgs.symlinkJoin {
              name = "nixr-${cfg.nixr.package.version or "wrapped"}";
              paths = [cfg.nixr.package];
              nativeBuildInputs = [pkgs.makeBinaryWrapper];
              postBuild = ''
                wrapProgram $out/bin/nixr --add-flags ${lib.escapeShellArg "--config ${nixrConfig}"}
              '';
            })
          ];
        })
      ];
    };
    default = nix-relay;
  };
}
