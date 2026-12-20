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
    ) ''--github-token-file "$CREDENTIALS_DIRECTORY/github-token"'';
in
{
  options.services.nixpkgs-notifier = shared.options;

  config = lib.mkIf cfg.enable {
    assertions = shared.mkSharedAssertions cfg;

    environment.systemPackages = [ cfg.package ];

    environment.variables = lib.mkIf (cfg.listenAddress != "127.0.0.1:8787") {
      NIXPKGS_NOTIFIER_API_URL = "http://${cfg.listenAddress}";
    };

    systemd.services.nixpkgs-notifier = {
      description = "Nixpkgs pull request and issue milestone notifier";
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
          ++ lib.optional (cfg.githubTokenFile != null) "github-token:${cfg.githubTokenFile}";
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
  };
}
