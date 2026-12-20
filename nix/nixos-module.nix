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

  coreArgs = [
    "serve"
    "--listen"
    cfg.listenAddress
    "--db-path"
    "/var/lib/nixpkgs-notifier/state.db"
    "--poll-interval-secs"
    (toString cfg.pollInterval)
  ];

  watchArgs = lib.concatMap (item: [
    "--watch"
    (toString item)
  ]) cfg.watch;

  commandParts =
    [
      "exec"
      (lib.escapeShellArg (lib.getExe cfg.package))
      (lib.escapeShellArgs coreArgs)
      ''--discord-webhook-url-file "$CREDENTIALS_DIRECTORY/discord-webhook"''
    ]
    ++ lib.optional (
      cfg.githubTokenFile != null
    ) ''--github-token-file "$CREDENTIALS_DIRECTORY/github-token"''
    ++ lib.optional (watchArgs != [ ]) (lib.escapeShellArgs watchArgs);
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
          [
            "discord-webhook:${cfg.discordWebhookUrlFile}"
          ]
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
