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
    ]
    ++ lib.optionals (cfg.apiKeyFile != null) [
      "--api-key-file"
      cfg.apiKeyFile
    ];

  startScript = pkgs.writeShellScript "nixpkgs-notifier-user-start" ''
    ${pkgs.coreutils}/bin/mkdir -p ${lib.escapeShellArg stateDir}
    exec ${lib.escapeShellArg (lib.getExe cfg.package)} ${lib.escapeShellArgs serveArgs}
  '';
in
{
  options.services.nixpkgs-notifier = shared.options;

  config = lib.mkMerge [
    {
      assertions = shared.mkSharedAssertions cfg;
    }

    (lib.mkIf cfg.installCli {
      home.packages = [ cfg.package ];

      home.sessionVariables =
        (lib.optionalAttrs (effectiveClientApiUrl != null) {
          NIXPKGS_NOTIFIER_API_URL = effectiveClientApiUrl;
        })
        // (lib.optionalAttrs (cfg.apiKeyFile != null) {
          NIXPKGS_NOTIFIER_API_KEY_FILE = cfg.apiKeyFile;
        });

      xdg.configFile."nixpkgs-notifier/config.toml" = lib.mkIf (clientSettings != { }) {
        source = shared.mkGeneratedClientConfigFile pkgs clientSettings;
      };
    })

    (lib.mkIf cfg.enable {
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
    })
  ];
}
