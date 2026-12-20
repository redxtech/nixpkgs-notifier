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

  stateDir = "${config.xdg.stateHome}/nixpkgs-notifier";

  serveArgs =
    [
      "serve"
      "--config"
      "${effectiveConfigFile}"
      "--listen"
      cfg.listenAddress
      "--db-path"
      "${stateDir}/state.db"
      "--poll-interval-secs"
      (toString cfg.pollInterval)
    ]
    ++ lib.optionals (cfg.discordWebhookUrlFile != null) [
      "--discord-webhook-url-file"
      cfg.discordWebhookUrlFile
    ]
    ++ lib.optionals (cfg.githubTokenFile != null) [
      "--github-token-file"
      cfg.githubTokenFile
    ];

  startScript = pkgs.writeShellScript "nixpkgs-notifier-user-start" ''
    ${pkgs.coreutils}/bin/mkdir -p ${lib.escapeShellArg stateDir}
    exec ${lib.escapeShellArg (lib.getExe cfg.package)} ${lib.escapeShellArgs serveArgs}
  '';
in
{
  options.services.nixpkgs-notifier = shared.options;

  config = lib.mkIf cfg.enable {
    assertions = shared.mkSharedAssertions cfg;

    home.packages = [ cfg.package ];

    home.sessionVariables = lib.mkIf (cfg.listenAddress != "127.0.0.1:8787") {
      NIXPKGS_NOTIFIER_API_URL = "http://${cfg.listenAddress}";
    };

    systemd.user.services.nixpkgs-notifier = {
      Unit = {
        Description = "Nixpkgs pull request and issue milestone notifier";
        After = [ "network-online.target" ];
        Wants = [ "network-online.target" ];
      };

      Install = {
        WantedBy = [ "default.target" ];
      };

      Service = {
        ExecStart = "${startScript}";
        Restart = "on-failure";
        RestartSec = "10s";
      };
    };
  };
}
