# Home Manager module for prstat. The TOML schema is the only schema:
# `settings` is written as-is to ~/.config/prstat/config.toml.
self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.prstat;
  toml = pkgs.formats.toml { };
  tmuxBin = "${cfg.package}/bin/prstat-tmux";
  profileExe = "${config.home.profileDirectory}/bin/${baseNameOf (lib.getExe cfg.package)}";
in
{
  options.programs.prstat = {
    enable = lib.mkEnableOption "prstat, a board of your open pull requests";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "prstat.packages.\${system}.default";
      description = "The prstat package to install.";
    };

    tmux = {
      enable = lib.mkEnableOption ''
        prstat-tmux for the board's hooks: `a` switches to the PR's tmux
        session, making a git worktree and session for it if needed, and
        cards show which PRs have one. Sets `settings.hooks.attach` and
        `settings.hooks.status` unless you set them yourself
      '';

      command = lib.mkOption {
        type = lib.types.str;
        default = "claude";
        description = "What a new session runs (prstat-tmux's `--command`).";
      };

      popupKey = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "P";
        description = ''
          When set, binds prefix + this key to open the board in a tmux
          popup (needs `programs.tmux.enable`). The popup closes after `a`.
        '';
      };
    };

    settings = lib.mkOption {
      type = toml.type;
      default = { };
      example = lib.literalExpression ''
        {
          repos = [ "my-org/my-repo" "my-org/*" ];
          bot = {
            login = "my-review-bot";
            name = "bot";
            status_marker = "<!-- my-review-bot:review-status -->";
            status_submitted = "Review submitted";
            question_marker = "<!-- my-review-bot:question";
          };
          reviewers.ignore = [ "coderabbitai" ];
        }
      '';
      description = ''
        Contents of {file}`$XDG_CONFIG_HOME/prstat/config.toml`. See the README
        for every key. Left empty, no config file is written.
      '';
    };
  };

  config = lib.mkIf cfg.enable (
    lib.mkMerge [
      {
        home.packages = [ cfg.package ];
        xdg.configFile."prstat/config.toml" = lib.mkIf (cfg.settings != { }) {
          source = toml.generate "prstat-config.toml" cfg.settings;
        };
      }
      (lib.mkIf cfg.tmux.enable {
        programs.prstat.settings.hooks = {
          attach = lib.mkDefault "${tmuxBin} attach --command ${lib.escapeShellArg cfg.tmux.command}";
          status = lib.mkDefault "${tmuxBin} status";
        };
      })
      (lib.mkIf (cfg.tmux.enable && cfg.tmux.popupKey != null) {
        assertions = [
          {
            assertion = config.programs.tmux.enable;
            message = "programs.prstat.tmux.popupKey needs programs.tmux.enable = true.";
          }
        ];
        programs.tmux.extraConfig = ''
          bind ${lib.escapeShellArg cfg.tmux.popupKey} display-popup -E -w 90% -h 85% -d "#{pane_current_path}" ${profileExe}
        '';
      })
    ]
  );
}
