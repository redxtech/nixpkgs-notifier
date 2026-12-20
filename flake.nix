{
  description = "Self-hosted Nixpkgs PR and issue milestone notifier";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      supportedSystems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      linuxSystems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = nixpkgs.lib.genAttrs supportedSystems;

      mkPackage = pkgs:
        let
          cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
        in
        pkgs.rustPlatform.buildRustPackage {
          pname = cargoToml.package.name;
          version = cargoToml.package.version;

          src = pkgs.lib.cleanSourceWith {
            src = ./.;
            filter = path: type:
              let
                relPath = pkgs.lib.removePrefix (toString ./. + "/") (toString path);
              in
              relPath == "Cargo.toml"
              || relPath == "Cargo.lock"
              || relPath == "src"
              || pkgs.lib.hasPrefix "src/" relPath
              || relPath == "tests"
              || pkgs.lib.hasPrefix "tests/" relPath
              || relPath == "web"
              || pkgs.lib.hasPrefix "web/" relPath
              || relPath == "assets"
              || pkgs.lib.hasPrefix "assets/" relPath;
          };

          cargoLock.lockFile = ./Cargo.lock;

          nativeBuildInputs = [
            pkgs.pkg-config
          ];

          buildInputs = [
            pkgs.sqlite
          ];

          meta = {
            description = cargoToml.package.description;
            license = pkgs.lib.licenses.mit;
            mainProgram = "nixpkgs-notifier";
          };
        };

      mkDockerImage = pkgs: pkg:
        pkgs.dockerTools.buildLayeredImage {
          name = "nixpkgs-notifier";
          tag = "latest";
          contents = [
            pkg
            pkgs.cacert
          ];
          extraCommands = ''
            mkdir -p data tmp
            chmod 0777 data
            chmod 1777 tmp
          '';
          config = {
            Entrypoint = [ "${pkg}/bin/nixpkgs-notifier" ];
            Cmd = [ "serve" ];
            WorkingDir = "/data";
            Env = [
              "NIXPKGS_NOTIFIER_LISTEN=0.0.0.0:8787"
              "NIXPKGS_NOTIFIER_DB_PATH=/data/state.db"
              "SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
            ];
            ExposedPorts = {
              "8787/tcp" = { };
            };
            Volumes = {
              "/data" = { };
            };
          };
        };

      nixosModule = import ./nix/nixos-module.nix { inherit self; };
      hmModule = import ./nix/hm-module.nix { inherit self; };
    in
    {
      packages = forAllSystems (system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          pkg = mkPackage pkgs;
        in
        {
          default = pkg;
          nixpkgs-notifier = pkg;
        }
        // nixpkgs.lib.optionalAttrs (builtins.elem system linuxSystems) {
          dockerImage = mkDockerImage pkgs pkg;
        }
      );

      devShells = forAllSystems (system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = pkgs.mkShell {
            packages = with pkgs; [
              rustc
              cargo
              clippy
              rustfmt
              pkg-config
              sqlite
            ];
          };
        }
      );

      nixosModules = {
        default = nixosModule;
        nixpkgs-notifier = nixosModule;
      };

      homeManagerModules = {
        default = hmModule;
        nixpkgs-notifier = hmModule;
      };

      checks = forAllSystems (system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          lib = nixpkgs.lib;
          pkg = self.packages.${system}.default;

          hmStubModule = { lib, ... }: {
            options = {
              assertions = lib.mkOption {
                type = lib.types.listOf lib.types.unspecified;
                default = [ ];
              };
              xdg.stateHome = lib.mkOption {
                type = lib.types.str;
                default = "/home/alice/.local/state";
              };
              home.packages = lib.mkOption {
                type = lib.types.listOf lib.types.package;
                default = [ ];
              };
              home.sessionVariables = lib.mkOption {
                type = lib.types.attrsOf lib.types.str;
                default = { };
              };
              systemd.user.services = lib.mkOption {
                type = lib.types.attrsOf lib.types.anything;
                default = { };
              };
            };
          };

          hmEval = lib.evalModules {
            modules = [
              hmStubModule
              hmModule
              {
                _module.args = { inherit pkgs; };
                services.nixpkgs-notifier = {
                  enable = true;
                  listenAddress = "127.0.0.1:9123";
                  pollInterval = 180;
                  discordWebhookUrl = "https://discord.com/api/webhooks/123456/example";
                  githubToken = "ghp_example";
                  defaultRepo = "NixOS/nixpkgs";
                  branches = [
                    "nixpkgs-unstable"
                    "nixos-unstable"
                  ];
                  baseBranches = [
                    "master"
                    "staging"
                    "staging-next"
                  ];
                  events = [
                    "branch:nixos-unstable"
                    "pr_closed"
                    "issue_closed"
                  ];
                  repos."nix-community/home-manager" = {
                    branches = [ "release-25.05" ];
                    baseBranches = [ "master" ];
                    events = [
                      "pr_merged"
                      "pr_branch"
                    ];
                  };
                  watch = [
                    351234
                    "#351235"
                    "nix-community/home-manager#5432"
                  ];
                };
              }
            ];
          };

          hmAssertionsOk = lib.all (a: a.assertion) hmEval.config.assertions;
          hmUnitExists = hmEval.config.systemd.user.services ? nixpkgs-notifier;
          hmEnvOk = hmEval.config.home.sessionVariables.NIXPKGS_NOTIFIER_API_URL == "http://127.0.0.1:9123";

          hmStoreRejectEval = lib.evalModules {
            modules = [
              hmStubModule
              hmModule
              {
                _module.args = { inherit pkgs; };
                services.nixpkgs-notifier = {
                  enable = true;
                  discordWebhookUrlFile = "${builtins.storeDir}/fake-secret";
                };
              }
            ];
          };
          hmRejectsStoreSecret = !(lib.all (a: a.assertion) hmStoreRejectEval.config.assertions);

          hmBadRepoEval = lib.evalModules {
            modules = [
              hmStubModule
              hmModule
              {
                _module.args = { inherit pkgs; };
                services.nixpkgs-notifier = {
                  enable = true;
                  discordWebhookUrlFile = "/run/user/1000/secrets/discord-webhook";
                  defaultRepo = "invalid-repo";
                };
              }
            ];
          };
          hmRejectsBadRepo = !(lib.all (a: a.assertion) hmBadRepoEval.config.assertions);

          hmCheck =
            assert hmAssertionsOk;
            assert hmUnitExists;
            assert hmEnvOk;
            assert hmRejectsStoreSecret;
            assert hmRejectsBadRepo;
            pkgs.runCommand "hm-module-eval-check" { } ''
              grep -q -- '--config' ${hmEval.config.systemd.user.services.nixpkgs-notifier.Service.ExecStart}
              echo "${hmEval.config.systemd.user.services.nixpkgs-notifier.Service.ExecStart}" > "$out"
            '';

          linuxChecks = lib.optionalAttrs (builtins.elem system linuxSystems) (
            let
              nixosEval = nixpkgs.lib.nixosSystem {
                inherit system;
                modules = [
                  nixosModule
                  {
                    boot.isContainer = true;
                    system.stateVersion = "25.05";
                    services.nixpkgs-notifier = {
                      enable = true;
                      listenAddress = "127.0.0.1:9123";
                      pollInterval = 180;
                      discordWebhookUrlFile = "/run/secrets/discord-webhook";
                      githubTokenFile = "/run/secrets/github-token";
                      defaultRepo = "NixOS/nixpkgs";
                      branches = [
                        "nixpkgs-unstable"
                        "nixos-unstable"
                      ];
                      baseBranches = [
                        "master"
                        "staging"
                        "staging-next"
                      ];
                      events = [
                        "pr_merged"
                        "branch:nixos-unstable"
                        "pr_closed"
                        "issue_closed"
                      ];
                      repos."nix-community/home-manager" = {
                        branches = [ "release-25.05" ];
                        baseBranches = [ "master" ];
                        events = [
                          "pr_merged"
                          "pr_branch"
                        ];
                      };
                      watch = [
                        351234
                        "nix-community/home-manager#5432"
                        "https://github.com/NixOS/nixpkgs/pull/351236"
                      ];
                    };
                  }
                ];
              };
              svc = nixosEval.config.systemd.services.nixpkgs-notifier;
            in
            {
              docker-image = self.packages.${system}.dockerImage;
              nixos-module-eval =
                assert lib.all (a: a.assertion) nixosEval.config.assertions;
                assert svc.serviceConfig.DynamicUser == true;
                assert svc.serviceConfig.StateDirectory == "nixpkgs-notifier";
                assert nixosEval.config.environment.variables.NIXPKGS_NOTIFIER_API_URL == "http://127.0.0.1:9123";
                assert lib.hasInfix "--config" svc.script;
                pkgs.runCommand "nixos-module-eval-check" { } ''
                  printf '%s\n' ${lib.escapeShellArg svc.script} > "$out"
                '';
            }
          );
        in
        {
          package = pkg;
          hm-module-eval = hmCheck;
        } // linuxChecks
      );
    };
}
