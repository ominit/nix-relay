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
      settingsFormat = pkgs.formats.toml {};
      nixrConfig = settingsFormat.generate "nixr.toml" cfg.nixr.settings;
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
          port = lib.mkOption {
            type = lib.types.port;
            default = 7375;
            description = "Port the server listens on.";
          };
          cacheUrl = lib.mkOption {
            type = lib.types.str;
            example = "http://cache.example.com:5000";
            description = "HTTP binary cache that serves the cache host's store. Workers and nixr fetch built paths from it.";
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
          cacheHost = lib.mkOption {
            type = lib.types.bool;
            default = cfg.server.enable;
            defaultText = lib.literalExpression "config.services.nix-relay.server.enable";
            description = "Whether the relay's cache serves this machine's store. The cache host evaluates builds, imports the paths other workers build and skips copying paths to and from the cache.";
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
          settings = lib.mkOption {
            type = lib.types.submodule {
              freeformType = settingsFormat.type;
              options.relay = lib.mkOption {
                type = lib.types.str;
                default = cfg.relay;
                defaultText = lib.literalExpression "config.services.nix-relay.relay";
                description = "WebSocket URL of the relay.";
              };
            };
            default = {};
            description = "Contents of nixr's config.toml. The installed nixr reads it from the Nix store through `--config`.";
          };
          finalPackage = lib.mkOption {
            type = lib.types.package;
            readOnly = true;
            description = "nixr wrapped to use the generated config.toml.";
          };
        };
      };

      config = lib.mkMerge [
        (lib.mkIf cfg.server.enable {
          systemd.services.nix-relay-server = {
            description = "nix-relay server";
            wantedBy = ["multi-user.target"];
            wants = ["network-online.target"];
            after = ["network-online.target"];
            serviceConfig = {
              ExecStart = utils.escapeSystemdExecArgs [
                (lib.getExe' cfg.server.package "nix-relay-server")
                "--listen"
                "[::]:${toString cfg.server.port}"
                "--cache-url"
                cfg.server.cacheUrl
              ];
              DynamicUser = true;
              Restart = "always";
              RestartSec = 5;
            };
          };
        })

        (lib.mkIf cfg.worker.enable {
          systemd.services.nix-relay-worker = {
            description = "nix-relay worker";
            wantedBy = ["multi-user.target"];
            wants = ["network-online.target"];
            after = ["network-online.target"];
            path = [config.nix.package];
            serviceConfig = {
              ExecStart = utils.escapeSystemdExecArgs (
                [
                  (lib.getExe' cfg.worker.package "nix-relay-worker")
                  "--relay"
                  cfg.relay
                ]
                ++ lib.optional cfg.worker.cacheHost "--cache-host"
              );
              Restart = "always";
              RestartSec = 5;
            };
          };
        })

        (lib.mkIf cfg.nixr.enable {
          services.nix-relay.nixr.finalPackage = pkgs.symlinkJoin {
            name = "nixr-${cfg.nixr.package.version or "wrapped"}";
            paths = [cfg.nixr.package];
            nativeBuildInputs = [pkgs.makeWrapper];
            postBuild = ''
              wrapProgram $out/bin/nixr --add-flags ${lib.escapeShellArg "--config ${nixrConfig}"}
            '';
            meta.mainProgram = "nixr";
          };
          environment.systemPackages = [cfg.nixr.finalPackage];
        })
      ];
    };
    default = nix-relay;
  };
}
