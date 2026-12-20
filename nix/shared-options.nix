{ lib, defaultPackage }:
let
  isNonEmpty = value: lib.strings.trim value != "";
  isOutsideNixStore = value: !lib.hasPrefix builtins.storeDir (lib.strings.trim value);
in
{
  options = {
    enable = lib.mkEnableOption "nixpkgs-notifier service";

    package = lib.mkOption {
      type = lib.types.package;
      default = defaultPackage;
      defaultText = lib.literalExpression "self.packages.\${pkgs.stdenv.hostPlatform.system}.default";
      description = "The nixpkgs-notifier package to run and install.";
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

    discordWebhookUrlFile = lib.mkOption {
      type = lib.types.str;
      example = "/run/secrets/nixpkgs-notifier-discord-webhook";
      description = ''
        Runtime path to a file that contains the Discord webhook URL.
        Do not use a path inside /nix/store.
      '';
    };

    githubTokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "/run/secrets/nixpkgs-notifier-github-token";
      description = ''
        Runtime path to a file that contains a GitHub token.
        Set this option to raise the GitHub API rate limit from 60 to 5,000 requests per hour.
        Do not use a path inside /nix/store.
      '';
    };

    watch = lib.mkOption {
      type = lib.types.listOf (lib.types.either lib.types.ints.positive lib.types.str);
      default = [ ];
      example = [
        351234
        "#351235"
        "https://github.com/NixOS/nixpkgs/pull/351236"
      ];
      description = ''
        Nixpkgs pull requests and issues to seed on service startup.
        Each item can be a positive integer, a `#number` string, or a NixOS/nixpkgs GitHub URL.
      '';
    };
  };

  mkSharedAssertions = cfg: [
    {
      assertion = isNonEmpty cfg.discordWebhookUrlFile;
      message = "services.nixpkgs-notifier.discordWebhookUrlFile must not be empty.";
    }
    {
      assertion = isOutsideNixStore cfg.discordWebhookUrlFile;
      message = "services.nixpkgs-notifier.discordWebhookUrlFile must point to a runtime file outside ${builtins.storeDir}.";
    }
    {
      assertion = cfg.githubTokenFile == null || isNonEmpty cfg.githubTokenFile;
      message = "services.nixpkgs-notifier.githubTokenFile must not be empty when set.";
    }
    {
      assertion = cfg.githubTokenFile == null || isOutsideNixStore cfg.githubTokenFile;
      message = "services.nixpkgs-notifier.githubTokenFile must point to a runtime file outside ${builtins.storeDir}.";
    }
  ];
}
