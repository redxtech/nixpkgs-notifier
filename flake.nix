{
  description = "self-hosted nixpkgs PR and issue milestone notifier";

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
              xdg.configFile = lib.mkOption {
                type = lib.types.attrsOf lib.types.anything;
                default = { };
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

          evalHm = serviceCfg:
            lib.evalModules {
              modules = [
                hmStubModule
                hmModule
                {
                  _module.args = { inherit pkgs; };
                  services.nixpkgs-notifier = serviceCfg;
                }
              ];
            };

          hmEval = evalHm {
            enable = true;
            listenAddress = "127.0.0.1:9123";
            pollInterval = 180;
            discordWebhookUrl = "https://discord.com/api/webhooks/123456/example";
            githubToken = "ghp_example";
            apiKeyFile = "/run/secrets/api-key";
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

          hmAssertionsOk = lib.all (a: a.assertion) hmEval.config.assertions;
          hmUnitExists = hmEval.config.systemd.user.services ? nixpkgs-notifier;
          hmPkgInstalled = builtins.elem pkg hmEval.config.home.packages;
          hmEnvOk =
            hmEval.config.home.sessionVariables.NIXPKGS_NOTIFIER_API_URL == "http://127.0.0.1:9123"
            && hmEval.config.home.sessionVariables.NIXPKGS_NOTIFIER_API_KEY_FILE == "/run/secrets/api-key";
          hmClientConfigExists = hmEval.config.xdg.configFile ? "nixpkgs-notifier/config.toml";

          hmClientEval = evalHm {
            apiUrl = "https://notifier.example.com";
            apiKeyFile = "/run/secrets/client-key";
          };
          hmClientOk =
            lib.all (a: a.assertion) hmClientEval.config.assertions
            && builtins.elem pkg hmClientEval.config.home.packages
            && !(hmClientEval.config.systemd.user.services ? nixpkgs-notifier)
            && hmClientEval.config.home.sessionVariables.NIXPKGS_NOTIFIER_API_URL == "https://notifier.example.com"
            && hmClientEval.config.home.sessionVariables.NIXPKGS_NOTIFIER_API_KEY_FILE == "/run/secrets/client-key"
            && hmClientEval.config.xdg.configFile ? "nixpkgs-notifier/config.toml";

          hmOptOutEval = evalHm {
            enable = false;
            installCli = false;
          };
          hmOptOutOk =
            lib.all (a: a.assertion) hmOptOutEval.config.assertions
            && !(builtins.elem pkg hmOptOutEval.config.home.packages)
            && !(hmOptOutEval.config.systemd.user.services ? nixpkgs-notifier)
            && !(hmOptOutEval.config.xdg.configFile ? "nixpkgs-notifier/config.toml");

          hmIpv6InlineKeyEval = evalHm {
            enable = true;
            listenAddress = "[::]:9123";
            discordWebhookUrl = "https://discord.com/api/webhooks/123456/example";
            apiKey = "inline-secret";
            notifyOnAdd = false;
          };
          hmIpv6InlineKeyOk =
            lib.all (a: a.assertion) hmIpv6InlineKeyEval.config.assertions
            && hmIpv6InlineKeyEval.config.services.nixpkgs-notifier.notifyOnAdd == false
            && hmEval.config.services.nixpkgs-notifier.notifyOnAdd == true
            && hmIpv6InlineKeyEval.config.home.sessionVariables.NIXPKGS_NOTIFIER_API_URL == "http://[::1]:9123"
            && !(hmIpv6InlineKeyEval.config.home.sessionVariables ? NIXPKGS_NOTIFIER_API_KEY)
            && !(hmIpv6InlineKeyEval.config.home.sessionVariables ? NIXPKGS_NOTIFIER_API_KEY_FILE)
            && hmIpv6InlineKeyEval.config.xdg.configFile ? "nixpkgs-notifier/config.toml";

          hmStoreRejectEval = evalHm {
            enable = true;
            discordWebhookUrlFile = "${builtins.storeDir}/fake-secret";
          };
          hmRejectsStoreSecret = !(lib.all (a: a.assertion) hmStoreRejectEval.config.assertions);

          hmBadRepoEval = evalHm {
            enable = true;
            discordWebhookUrlFile = "/run/user/1000/secrets/discord-webhook";
            defaultRepo = "invalid-repo";
          };
          hmRejectsBadRepo = !(lib.all (a: a.assertion) hmBadRepoEval.config.assertions);

          hmApiKeyStoreRejectEval = evalHm {
            apiKeyFile = "${builtins.storeDir}/fake-api-key";
          };
          hmRejectsStoreApiKey = !(lib.all (a: a.assertion) hmApiKeyStoreRejectEval.config.assertions);

          hmBothApiKeysRejectEval = evalHm {
            apiKey = "inline-key";
            apiKeyFile = "/run/secrets/api-key";
          };
          hmRejectsBothApiKeys = !(lib.all (a: a.assertion) hmBothApiKeysRejectEval.config.assertions);

          hmMissingWebhookRejectEval = evalHm {
            enable = true;
          };
          hmRejectsMissingWebhook = !(lib.all (a: a.assertion) hmMissingWebhookRejectEval.config.assertions);

          hmCheck =
            assert hmAssertionsOk;
            assert hmUnitExists;
            assert hmPkgInstalled;
            assert hmEnvOk;
            assert hmClientConfigExists;
            assert hmClientOk;
            assert hmOptOutOk;
            assert hmIpv6InlineKeyOk;
            assert hmRejectsStoreSecret;
            assert hmRejectsBadRepo;
            assert hmRejectsStoreApiKey;
            assert hmRejectsBothApiKeys;
            assert hmRejectsMissingWebhook;
            pkgs.runCommand "hm-module-eval-check" { } ''
              grep -q -- '--config' ${hmEval.config.systemd.user.services.nixpkgs-notifier.Service.ExecStart}
              grep -q -- '--api-key-file /run/secrets/api-key' ${hmEval.config.systemd.user.services.nixpkgs-notifier.Service.ExecStart}
              echo "${hmEval.config.systemd.user.services.nixpkgs-notifier.Service.ExecStart}" > "$out"
            '';

          linuxChecks = lib.optionalAttrs (builtins.elem system linuxSystems) (
            let
              evalNixos = serviceCfg:
                nixpkgs.lib.nixosSystem {
                  inherit system;
                  modules = [
                    nixosModule
                    {
                      boot.isContainer = true;
                      system.stateVersion = "25.05";
                      services.nixpkgs-notifier = serviceCfg;
                    }
                  ];
                };

              nixosEval = evalNixos {
                enable = true;
                openFirewall = true;
                listenAddress = "0.0.0.0:9123";
                pollInterval = 180;
                discordWebhookUrlFile = "/run/secrets/discord-webhook";
                githubTokenFile = "/run/secrets/github-token";
                apiKeyFile = "/run/secrets/api-key";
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
              svc = nixosEval.config.systemd.services.nixpkgs-notifier;

              nixosClientEval = evalNixos {
                apiUrl = "https://notifier.example.com";
                apiKeyFile = "/run/secrets/client-key";
              };

              nixosOptOutEval = evalNixos {
                enable = false;
                installCli = false;
              };

              nixosDisableNotifyOnAddEval = evalNixos {
                enable = true;
                discordWebhookUrlFile = "/run/secrets/discord-webhook";
                notifyOnAdd = false;
              };

              nixosApiKeyStoreRejectEval = evalNixos {
                apiKeyFile = "${builtins.storeDir}/fake-api-key";
              };

              nixosBothApiKeysRejectEval = evalNixos {
                apiKey = "inline-key";
                apiKeyFile = "/run/secrets/api-key";
              };

              nixosBadFirewallPortRejectEval = evalNixos {
                enable = true;
                openFirewall = true;
                listenAddress = "127.0.0.1";
                discordWebhookUrlFile = "/run/secrets/discord-webhook";
              };
            in
            {
              docker-image = self.packages.${system}.dockerImage;
              nixos-module-eval =
                assert lib.all (a: a.assertion) nixosEval.config.assertions;
                assert nixosEval.config.systemd.services ? nixpkgs-notifier;
                assert svc.serviceConfig.DynamicUser == true;
                assert svc.serviceConfig.StateDirectory == "nixpkgs-notifier";
                assert builtins.elem "api-key:/run/secrets/api-key" svc.serviceConfig.LoadCredential;
                assert lib.hasInfix "--config" svc.script;
                assert lib.hasInfix ''--api-key-file "$CREDENTIALS_DIRECTORY/api-key"'' svc.script;
                assert builtins.elem 9123 nixosEval.config.networking.firewall.allowedTCPPorts;
                assert builtins.elem pkg nixosEval.config.environment.systemPackages;
                assert nixosEval.config.environment.variables.NIXPKGS_NOTIFIER_API_URL == "http://127.0.0.1:9123";
                assert nixosEval.config.environment.variables.NIXPKGS_NOTIFIER_API_KEY_FILE == "/run/secrets/api-key";
                assert nixosEval.config.environment.etc ? "nixpkgs-notifier/config.toml";
                assert lib.all (a: a.assertion) nixosClientEval.config.assertions;
                assert builtins.elem pkg nixosClientEval.config.environment.systemPackages;
                assert !(nixosClientEval.config.systemd.services ? nixpkgs-notifier);
                assert nixosClientEval.config.environment.variables.NIXPKGS_NOTIFIER_API_URL == "https://notifier.example.com";
                assert nixosClientEval.config.environment.variables.NIXPKGS_NOTIFIER_API_KEY_FILE == "/run/secrets/client-key";
                assert nixosClientEval.config.environment.etc ? "nixpkgs-notifier/config.toml";
                assert lib.all (a: a.assertion) nixosOptOutEval.config.assertions;
                assert !(builtins.elem pkg nixosOptOutEval.config.environment.systemPackages);
                assert !(nixosOptOutEval.config.systemd.services ? nixpkgs-notifier);
                assert !(nixosOptOutEval.config.environment.etc ? "nixpkgs-notifier/config.toml");
                assert !(lib.all (a: a.assertion) nixosApiKeyStoreRejectEval.config.assertions);
                assert !(lib.all (a: a.assertion) nixosBothApiKeysRejectEval.config.assertions);
                assert !(lib.all (a: a.assertion) nixosBadFirewallPortRejectEval.config.assertions);
                assert nixosEval.config.services.nixpkgs-notifier.notifyOnAdd == true;
                assert lib.all (a: a.assertion) nixosDisableNotifyOnAddEval.config.assertions;
                assert nixosDisableNotifyOnAddEval.config.services.nixpkgs-notifier.notifyOnAdd == false;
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
