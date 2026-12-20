{ lib, defaultPackage }:
let
  isNonEmpty = value: lib.strings.trim value != "";
  isOutsideNixStore = value: !lib.hasPrefix builtins.storeDir (lib.strings.trim value);
  isValidRepoSlug =
    value:
    let
      trimmed = lib.strings.trim value;
      parts = lib.splitString "/" trimmed;
      isValidSegment =
        segment:
        segment != ""
        && segment != "."
        && segment != ".."
        && builtins.match "[A-Za-z0-9._-]+" segment != null;
    in
    builtins.length parts == 2 && lib.all isValidSegment parts;

  repoSubmodule = lib.types.submodule {
    options = {
      branches = lib.mkOption {
        type = lib.types.nullOr (lib.types.listOf lib.types.str);
        default = null;
        example = [ "release-25.05" ];
        description = "Downstream branches to track after pull requests merge in this repository.";
      };

      baseBranches = lib.mkOption {
        type = lib.types.nullOr (lib.types.listOf lib.types.str);
        default = null;
        example = [ "master" ];
        description = "Target base branches that trigger downstream branch tracking in this repository.";
      };

      events = lib.mkOption {
        type = lib.types.nullOr (lib.types.listOf lib.types.str);
        default = null;
        example = [
          "pr_merged"
          "pr_branch"
        ];
        description = ''
          Milestone event tokens that trigger notifications for this repository.
          When `null`, this repository inherits top-level `events`.
        '';
      };
    };
  };

  mkRepoSettings =
    repoCfg:
    lib.filterAttrs (_: value: value != null) {
      inherit (repoCfg) branches events;
      base_branches = repoCfg.baseBranches;
    };

  mkGeneratedConfigSettings =
    cfg:
    let
      renderedRepos = lib.mapAttrs (_: mkRepoSettings) cfg.repos;
    in
    {
      listen = cfg.listenAddress;
      poll_interval_secs = cfg.pollInterval;
      default_repo = cfg.defaultRepo;
      inherit (cfg) events;
      notify_on_add = cfg.notifyOnAdd;
      watch = map toString cfg.watch;
    }
    // lib.optionalAttrs (cfg.discordWebhookUrl != null) {
      discord_webhook_url = cfg.discordWebhookUrl;
    }
    // lib.optionalAttrs (cfg.githubToken != null) {
      github_token = cfg.githubToken;
    }
    // lib.optionalAttrs (cfg.apiKey != null) {
      api_key = cfg.apiKey;
    }
    // lib.optionalAttrs (cfg.branches != null) {
      inherit (cfg) branches;
    }
    // lib.optionalAttrs (cfg.baseBranches != null) {
      base_branches = cfg.baseBranches;
    }
    // lib.optionalAttrs (renderedRepos != { }) {
      repos = renderedRepos;
    };

  deriveLocalApiUrl =
    listenAddr:
    let
      trimmed = lib.strings.trim listenAddr;
    in
    if lib.hasPrefix "0.0.0.0:" trimmed then
      "http://127.0.0.1:${lib.removePrefix "0.0.0.0:" trimmed}"
    else if lib.hasPrefix "[::]:" trimmed then
      "http://[::1]:${lib.removePrefix "[::]:" trimmed}"
    else
      "http://${trimmed}";

  mkEffectiveClientApiUrl =
    cfg:
    if cfg.apiUrl != null then
      lib.strings.trim cfg.apiUrl
    else if cfg.enable && cfg.listenAddress != "127.0.0.1:8787" then
      deriveLocalApiUrl cfg.listenAddress
    else
      null;

  mkClientConfigSettings =
    cfg:
    lib.filterAttrs (_: value: value != null) {
      api_url = mkEffectiveClientApiUrl cfg;
      api_key = cfg.apiKey;
      api_key_file = cfg.apiKeyFile;
    };
in
{
  options = {
    enable = lib.mkOption {
      type = lib.types.bool;
      default = false;
      example = true;
      description = "Enable the background `nixpkgs-notifier` polling daemon.";
    };

    installCli = lib.mkOption {
      type = lib.types.bool;
      default = true;
      example = false;
      description = ''
        Install the `nixpkgs-notifier` CLI package into the system or user environment.
        When `true`, this option also writes configured client endpoint and API key settings.
      '';
    };

    package = lib.mkOption {
      type = lib.types.package;
      default = defaultPackage;
      defaultText = lib.literalExpression "self.packages.\${pkgs.stdenv.hostPlatform.system}.default";
      description = "The nixpkgs-notifier package to run and install.";
    };

    configFile = lib.mkOption {
      type = lib.types.nullOr (lib.types.either lib.types.path lib.types.str);
      default = null;
      example = "/etc/nixpkgs-notifier/config.toml";
      description = ''
        Optional path to a TOML configuration file for `nixpkgs-notifier serve`.
        When `null`, the module generates a non-secret TOML file from the module options.
      '';
    };

    listenAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1:8787";
      example = "127.0.0.1:9000";
      description = "Socket address where the local HTTP API server listens.";
    };

    pollInterval = lib.mkOption {
      type = lib.types.ints.positive;
      default = 300;
      example = 600;
      description = "Time in seconds between GitHub poll cycles.";
    };

    discordWebhookUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "https://discord.com/api/webhooks/123456/abcdef";
      description = ''
        Discord webhook URL string.
        Values set directly in Nix options are stored in /nix/store.
        Use `discordWebhookUrlFile` if you manage secrets outside /nix/store.
      '';
    };

    discordWebhookUrlFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "/run/secrets/nixpkgs-notifier-discord-webhook";
      description = ''
        Optional runtime path to a file that contains the Discord webhook URL.
        Do not use a path inside /nix/store.
      '';
    };

    githubToken = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "ghp_exampletoken";
      description = ''
        Optional GitHub personal access token string.
        Values set directly in Nix options are stored in /nix/store.
        Use `githubTokenFile` if you manage secrets outside /nix/store.
      '';
    };

    githubTokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "/run/secrets/nixpkgs-notifier-github-token";
      description = ''
        Optional runtime path to a file that contains a GitHub token.
        Set a token to raise the GitHub API rate limit from 60 to 5,000 requests per hour.
        Do not use a path inside /nix/store.
      '';
    };

    apiUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "https://notifier.example.com";
      description = "Optional base HTTP or HTTPS URL of the `nixpkgs-notifier` daemon for CLI client commands.";
    };

    apiKey = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Optional Bearer API key string.
        When `enable` is `true`, the daemon requires this key on write and poll routes.
        When `installCli` is `true`, CLI client commands send this key.
        Nix stores inline option strings in `/nix/store`.
        Use `apiKeyFile` for runtime secrets outside `/nix/store`.
      '';
    };

    apiKeyFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "/run/secrets/nixpkgs-notifier-api-key";
      description = ''
        Optional runtime path to a file that contains the Bearer API key.
        When `enable` is `true`, the daemon reads this file to protect write and poll routes.
        When `installCli` is `true`, CLI client commands read this file.
        Do not use a path inside `/nix/store`.
      '';
    };

    defaultRepo = lib.mkOption {
      type = lib.types.str;
      default = "NixOS/nixpkgs";
      example = "nix-community/home-manager";
      description = "Default GitHub repository in `owner/repo` format for bare item numbers.";
    };

    branches = lib.mkOption {
      type = lib.types.nullOr (lib.types.listOf lib.types.str);
      default = null;
      example = [
        "nixpkgs-unstable"
        "nixos-unstable"
      ];
      description = ''
        Downstream branches to track after pull requests merge in `defaultRepo`.
        When `null`, `NixOS/nixpkgs` tracks `nixpkgs-unstable` and `nixos-unstable`, and other repositories track no branches.
      '';
    };

    baseBranches = lib.mkOption {
      type = lib.types.nullOr (lib.types.listOf lib.types.str);
      default = null;
      example = [
        "master"
        "staging"
        "staging-next"
      ];
      description = ''
        Target base branches in `defaultRepo` that trigger downstream branch tracking.
        When `null`, `NixOS/nixpkgs` matches `master`, `staging`, and `staging-next`, and other repositories match `*`.
      '';
    };

    events = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [
        "pr_merged"
        "pr_branch"
        "pr_closed"
        "issue_closed"
      ];
      example = [
        "branch:nixos-unstable"
        "pr_closed"
        "issue_closed"
      ];
      description = ''
        Milestone event tokens that trigger Discord webhook notifications.
        Valid tokens are `pr_merged`, `pr_branch`, `branch:<name>`, `pr_closed`, `issue_closed`, `all`, and `none`.
      '';
    };

    notifyOnAdd = lib.mkOption {
      type = lib.types.bool;
      default = true;
      example = false;
      description = "Send a Discord webhook notification when a new pull request or issue is added to the watch list.";
    };

    repos = lib.mkOption {
      type = lib.types.attrsOf repoSubmodule;
      default = { };
      example = {
        "nix-community/home-manager" = {
          branches = [ "release-25.05" ];
          baseBranches = [ "master" ];
          events = [
            "pr_merged"
            "pr_branch"
          ];
        };
      };
      description = "Per-repository branch and notification rules keyed by `owner/repo` slug.";
    };

    watch = lib.mkOption {
      type = lib.types.listOf (lib.types.either lib.types.ints.positive lib.types.str);
      default = [ ];
      example = [
        351234
        "#351235"
        "nix-community/home-manager#5432"
        "https://github.com/NixOS/nixpkgs/pull/351236"
      ];
      description = ''
        Pull requests and issues to seed on service startup.
        Each item can be a positive integer, `#number`, `owner/repo#number`, or a GitHub pull request or issue URL.
      '';
    };
  };

  inherit
    deriveLocalApiUrl
    mkEffectiveClientApiUrl
    mkClientConfigSettings
    ;

  mkGeneratedConfigFile =
    pkgs: cfg:
    (pkgs.formats.toml { }).generate "nixpkgs-notifier.toml" (mkGeneratedConfigSettings cfg);

  mkGeneratedClientConfigFile =
    pkgs: settings:
    (pkgs.formats.toml { }).generate "nixpkgs-notifier-client.toml" settings;

  mkSharedAssertions = cfg: [
    {
      assertion =
        !cfg.enable
        || cfg.configFile != null
        || cfg.discordWebhookUrl != null
        || cfg.discordWebhookUrlFile != null;
      message = "Set services.nixpkgs-notifier.discordWebhookUrl, discordWebhookUrlFile, or configFile when services.nixpkgs-notifier.enable is true.";
    }
    {
      assertion = !(cfg.discordWebhookUrl != null && cfg.discordWebhookUrlFile != null);
      message = "Set either services.nixpkgs-notifier.discordWebhookUrl or discordWebhookUrlFile, not both.";
    }
    {
      assertion = cfg.discordWebhookUrl == null || isNonEmpty cfg.discordWebhookUrl;
      message = "services.nixpkgs-notifier.discordWebhookUrl must not be empty when set.";
    }
    {
      assertion = cfg.discordWebhookUrlFile == null || isNonEmpty cfg.discordWebhookUrlFile;
      message = "services.nixpkgs-notifier.discordWebhookUrlFile must not be empty when set.";
    }
    {
      assertion = cfg.discordWebhookUrlFile == null || isOutsideNixStore cfg.discordWebhookUrlFile;
      message = "services.nixpkgs-notifier.discordWebhookUrlFile must point to a runtime file outside ${builtins.storeDir}.";
    }
    {
      assertion = !(cfg.githubToken != null && cfg.githubTokenFile != null);
      message = "Set either services.nixpkgs-notifier.githubToken or githubTokenFile, not both.";
    }
    {
      assertion = cfg.githubToken == null || isNonEmpty cfg.githubToken;
      message = "services.nixpkgs-notifier.githubToken must not be empty when set.";
    }
    {
      assertion = cfg.githubTokenFile == null || isNonEmpty cfg.githubTokenFile;
      message = "services.nixpkgs-notifier.githubTokenFile must not be empty when set.";
    }
    {
      assertion = cfg.githubTokenFile == null || isOutsideNixStore cfg.githubTokenFile;
      message = "services.nixpkgs-notifier.githubTokenFile must point to a runtime file outside ${builtins.storeDir}.";
    }
    {
      assertion = !(cfg.apiKey != null && cfg.apiKeyFile != null);
      message = "Set either services.nixpkgs-notifier.apiKey or apiKeyFile, not both.";
    }
    {
      assertion = cfg.apiKey == null || isNonEmpty cfg.apiKey;
      message = "services.nixpkgs-notifier.apiKey must not be empty when set.";
    }
    {
      assertion = cfg.apiKeyFile == null || isNonEmpty cfg.apiKeyFile;
      message = "services.nixpkgs-notifier.apiKeyFile must not be empty when set.";
    }
    {
      assertion = cfg.apiKeyFile == null || isOutsideNixStore cfg.apiKeyFile;
      message = "services.nixpkgs-notifier.apiKeyFile must point to a runtime file outside ${builtins.storeDir}.";
    }
    {
      assertion = cfg.apiUrl == null || isNonEmpty cfg.apiUrl;
      message = "services.nixpkgs-notifier.apiUrl must not be empty when set.";
    }
    {
      assertion = cfg.configFile == null || isNonEmpty (toString cfg.configFile);
      message = "services.nixpkgs-notifier.configFile must not be empty when set.";
    }
    {
      assertion = isValidRepoSlug cfg.defaultRepo;
      message = "services.nixpkgs-notifier.defaultRepo must use non-empty owner/repo format.";
    }
    {
      assertion = lib.all isValidRepoSlug (builtins.attrNames cfg.repos);
      message = "services.nixpkgs-notifier.repos keys must use non-empty owner/repo format.";
    }
  ];
}
