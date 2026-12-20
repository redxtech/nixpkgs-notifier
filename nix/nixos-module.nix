{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.nixpkgs-notifier;
  defaultPackage = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
  shared = import ./shared-options.nix {
    inherit lib defaultPackage;
  };

  effectiveConfigFile =
    if cfg.configFile != null then cfg.configFile else shared.mkGeneratedConfigFile pkgs cfg;

  effectiveClientApiUrl = shared.mkEffectiveClientApiUrl cfg;
  clientSettings = shared.mkClientConfigSettings cfg;

  listenPortMatch = builtins.match ".*:([0-9]+)" (lib.strings.trim cfg.listenAddress);
  listenPort =
    if listenPortMatch == null then null else lib.toInt (builtins.head listenPortMatch);

  coreArgs = [
    "serve"
    "--config"
    "${effectiveConfigFile}"
    "--listen"
    cfg.listenAddress
    "--db-path"
    "/var/lib/nixpkgs-notifier/state.db"
    "--poll-interval-secs"
    (toString cfg.pollInterval)
  ];

  commandParts =
    [
      "exec"
      (lib.escapeShellArg (lib.getExe cfg.package))
      (lib.escapeShellArgs coreArgs)
    ]
    ++ lib.optional (
      cfg.discordWebhookUrlFile != null
    ) ''--discord-webhook-url-file "$CREDENTIALS_DIRECTORY/discord-webhook"''
    ++ lib.optional (
      cfg.githubTokenFile != null
    ) ''--github-token-file "$CREDENTIALS_DIRECTORY/github-token"''
    ++ lib.optional (
      cfg.apiKeyFile != null
    ) ''--api-key-file "$CREDENTIALS_DIRECTORY/api-key"'';
in
{
  options.services.nixpkgs-notifier = shared.options // {
    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      example = true;
      description = "open the TCP port from `listenAddress` in the firewall when the daemon is enabled.";
    };
  };

  config = lib.mkMerge [
    {
      assertions = shared.mkSharedAssertions cfg ++ [
        {
          assertion =
            !(cfg.enable && cfg.openFirewall)
            || (listenPort != null && listenPort >= 1 && listenPort <= 65535);
          message = "services.nixpkgs-notifier.listenAddress must end with a valid TCP port when openFirewall is true.";
        }
      ];
    }

    (lib.mkIf cfg.installCli {
      environment.systemPackages = [ cfg.package ];

      environment.variables =
        (lib.optionalAttrs (effectiveClientApiUrl != null) {
          NIXPKGS_NOTIFIER_API_URL = effectiveClientApiUrl;
        })
        // (lib.optionalAttrs (cfg.apiKeyFile != null) {
          NIXPKGS_NOTIFIER_API_KEY_FILE = cfg.apiKeyFile;
        });

      environment.etc."nixpkgs-notifier/config.toml" = lib.mkIf (clientSettings != { }) {
        source = shared.mkGeneratedClientConfigFile pkgs clientSettings;
      };
    })

    (lib.mkIf cfg.enable {
      networking.firewall.allowedTCPPorts = lib.mkIf (cfg.openFirewall && listenPort != null) [
        listenPort
      ];

      systemd.services.nixpkgs-notifier = {
        description = "nixpkgs pull request and issue milestone notifier";
        after = [ "network-online.target" ];
        wants = [ "network-online.target" ];
        wantedBy = [ "multi-user.target" ];

        script = lib.concatStringsSep " " commandParts;

        serviceConfig = {
          DynamicUser = true;
          StateDirectory = "nixpkgs-notifier";
          LoadCredential =
            lib.optional (
              cfg.discordWebhookUrlFile != null
            ) "discord-webhook:${cfg.discordWebhookUrlFile}"
            ++ lib.optional (cfg.githubTokenFile != null) "github-token:${cfg.githubTokenFile}"
            ++ lib.optional (cfg.apiKeyFile != null) "api-key:${cfg.apiKeyFile}";
          ProtectSystem = "strict";
          ProtectHome = true;
          PrivateTmp = true;
          NoNewPrivileges = true;
          LockPersonality = true;
          RestrictSUIDSGID = true;
          Restart = "on-failure";
          RestartSec = "10s";
        };
      };
    })
  ];
}
