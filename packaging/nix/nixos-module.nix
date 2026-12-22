# SPDX-FileCopyrightText: 2026 Gundu Labs
# SPDX-License-Identifier: GPL-3.0-or-later

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.gaze;

  settingsFormat = pkgs.formats.toml { };

  # Merge user `settings` over the upstream default config.
  defaultSettings = builtins.fromTOML (builtins.readFile ../config/config.toml);
  userSecuritySettings = cfg.settings.security or { };
  legacySecurityThreshold = userSecuritySettings.threshold or null;
  normalizedSecuritySettings =
    (removeAttrs userSecuritySettings [ "threshold" ])
    // lib.optionalAttrs (legacySecurityThreshold != null) {
      rgb_threshold = userSecuritySettings.rgb_threshold or legacySecurityThreshold;
      ir_threshold = userSecuritySettings.ir_threshold or legacySecurityThreshold;
    };
  normalizedSettings = cfg.settings // lib.optionalAttrs (cfg.settings ? security) {
    security = normalizedSecuritySettings;
  };
  configFile = settingsFormat.generate "gaze-config.toml" (
    lib.recursiveUpdate defaultSettings normalizedSettings
  );

  pamModule = "${cfg.package}/lib/security/pam_gaze.so";
  pamPackage = config.security.pam.package;
  kdeLoginServices = [ "sddm" "plasmalogin" ];

  gnomeExtensionUuid = cfg.gnome.extensionPackage.passthru.extensionUuid;
in
{
  options.services.gaze = {
    enable = lib.mkEnableOption "Gaze face authentication (gazed daemon, CLI, and PAM modules)";

    package = lib.mkOption {
      type = lib.types.package;
      description = "The gaze package providing gazed, the CLI, and the PAM modules.";
      defaultText = lib.literalExpression ''gaze.packages.''${system}.gaze'';
    };

    settings = lib.mkOption {
      type = settingsFormat.type;
      default = { };
      example = lib.literalExpression ''
        {
          security.level = "high";
          auth.require_confirmation_lock_screen = true;
        }
      '';
      description = ''
        Options for {file}`/etc/gaze/config.toml`, merged over the upstream
        defaults. See <https://gaze.gundulabs.com/guide/configuration>.
      '';
    };

    mutableConfig = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        If true, {file}`/etc/gaze/config.toml` is seeded from `settings` on
        first boot but stays editable afterwards (the GUI's settings page
        writes to it), matching the `noreplace` behaviour of the deb/rpm
        packages; later changes to `settings` do not overwrite an existing
        file. If false, the config is a read-only symlink managed entirely
        by `settings` and edits from the GUI fail.
      '';
    };

    pam.defaultServices = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [
        "sudo"
        "polkit-1"
      ];
      example = [
        "sudo"
        "polkit-1"
        "login"
      ];
      description = ''
        PAM services that get face authentication without any further
        configuration, matching what the deb, rpm, and Arch packages set up on
        install. Each entry only defaults
        {option}`security.pam.services.<name>.gaze.enable` to true, so an
        individual service can still be turned off with
        `security.pam.services.sudo.gaze.enable = false`.
      '';
    };

    tpm.tcti = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "device:/dev/tpm0";
      description = ''
        TCTI connection string for sealing template keys, exported to the
        daemon as `TPM2TOOLS_TCTI`. When null, the daemon prefers
        {file}`/dev/tpmrm0` and falls back to {file}`/dev/tpm0` when the
        resource-manager node is missing or unreadable. Set this only if
        neither node is the one you want, for example to reach a TPM through
        `tabrmd`.
      '';
    };

    gui = {
      enable = lib.mkEnableOption "the Gaze GTK4/Adwaita configuration GUI";

      package = lib.mkOption {
        type = lib.types.package;
        description = "The gaze-gui package.";
        defaultText = lib.literalExpression ''gaze.packages.''${system}.gaze-gui'';
      };
    };

    gnome = {
      enable = lib.mkEnableOption ''
        the Gaze GNOME Shell extension (lock screen face unlock). Turned on for
        every GNOME session by default, see
        {option}`services.gaze.gnome.enableForUsers`
      '';

      extensionPackage = lib.mkOption {
        type = lib.types.package;
        description = "The gaze-gnome-extension package.";
        defaultText = lib.literalExpression ''gaze.packages.''${system}.gaze-gnome-extension'';
      };

      enableForUsers = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Load the extension and turn on lock screen face auth in every GNOME
          user session, by writing dconf defaults into the `user` profile.
          Without this the extension is only installed, and each user has to
          turn it on from the Extensions app before face unlock works.

          These are defaults rather than locks, so a user who switches the
          extension off in the Extensions app, or face auth off in the
          extension preferences, keeps that choice.

          Set this to `false` if you manage `org/gnome/shell`
          `enabled-extensions` yourself, through home-manager or your own
          {option}`programs.dconf.profiles.user` database. Two system databases
          that both set the key shadow each other instead of merging, and only
          the one listed first in the profile takes effect.
        '';
      };

      gdmFaceLogin = lib.mkEnableOption ''
        face authentication at the GDM login screen itself (not just the lock
        screen). Keep password login working and read
        <https://gaze.gundulabs.com/guide/gnome> before enabling
      '';
    };

    kde = {
      lockScreen = lib.mkEnableOption ''
        hands-free face unlock on the KDE Plasma lock screen. KScreenLocker starts
        `kde-fingerprint` up front, alongside the password field, so face auth
        begins with no key press. Before Plasma 6.8 it starts `kde-smartcard` too,
        and Gaze takes that one when {option}`services.fprintd.enable` already owns
        the first, so face and finger race instead of queueing. From 6.8 on, Gaze
        shares `kde-fingerprint` with the reader and runs first. The equivalent of
        the `gaze-kde` package
      '';

      faceMethod = lib.mkEnableOption ''
        Gaze as the Face unlock method of Plasma 6.8 and later, through the
        `kde-face` PAM service, instead of the slot that starts by itself.
        Requires {option}`services.gaze.kde.lockScreen`. Each user also turns the
        method on in {file}`~/.config/kscreenlockerrc`; see
        <https://gaze.gundulabs.com/guide/kde#the-face-unlock-method>
      '';

      loginScreen = lib.mkEnableOption ''
        face authentication in the Plasma Login Manager / SDDM login stack. This
        only runs when the login form is submitted, exactly as a fingerprint
        reader does there, and KWallet will ask for its password unless
        `kde.unlockKwallet` is enabled and a wallet credential is enrolled. Read
        <https://gaze.gundulabs.com/guide/kde> before enabling
      '';

      loginScreenHandsFree = lib.mkEnableOption ''
        the `plasmalogin-fingerprint` PAM service, which a Plasma Login Manager
        carrying plasma-login-manager!185 runs before you type. Requires
        {option}`services.gaze.kde.loginScreen`. Only enable this once your
        Plasma Login Manager starts that service: while it exists, Gaze stands
        down in the submit-driven `plasmalogin` stack, so a greeter that never
        runs it gets no face authentication at all
      '';

      unlockKwallet = lib.mkEnableOption ''
        KWallet PAM credential handoff after a KDE face login. Requires
        {option}`services.gaze.kde.loginScreen` and sequential PAM authentication.
        Also enable `storage.unlock_kwallet`, TPM template encryption, and
        liveness in Gaze's runtime configuration, then enroll with
        `gaze keyring --kwallet`. This only wires PAM; it does not enroll a
        credential or change the runtime security settings. Lock-screen services
        never receive wallet credentials
      '';

      systemSettings = lib.mkOption {
        type = lib.types.bool;
        default = cfg.kde.lockScreen;
        defaultText = lib.literalExpression "config.services.gaze.kde.lockScreen";
        description = ''
          Whether to add the Gaze page to Plasma 6 System Settings, for managing
          faces and changing settings. Saving settings needs
          {option}`services.gaze.mutableConfig`.
        '';
      };

      settingsPackage = lib.mkOption {
        type = lib.types.package;
        description = "The gaze-kcm package.";
        defaultText = lib.literalExpression ''gaze.packages.''${system}.gaze-kcm'';
      };
    };
  };

  # Per-service knobs live on the nixpkgs PAM submodule, as `fprintAuth` and `howdy` do. Only
  # the type may be redeclared, since a `default`, `example`, or `description` collides.
  options.security.pam.services = lib.mkOption {
    type = lib.types.attrsOf (
      lib.types.submodule (
        { name, config, ... }:
        let
          walletLogin =
            cfg.enable && cfg.kde.unlockKwallet && lib.elem name kdeLoginServices && config.gaze.enable;
          gazeOrder = config.rules.auth.gaze.order;
          walletModule = "${config.kwallet.package}/lib/security/pam_kwallet5.so";
        in
        {
          options.gaze = {
            enable = lib.mkOption {
              type = lib.types.bool;
              default = cfg.enable && lib.elem name cfg.pam.defaultServices;
              defaultText = lib.literalExpression ''
                config.services.gaze.enable
                && lib.elem name config.services.gaze.pam.defaultServices
              '';
              description = ''
                Whether to attempt face authentication for this PAM service.
                The rule is inserted ahead of `pam_fprintd` and `pam_unix`, so
                face auth runs first and the fingerprint reader and password
                both remain fallbacks.
              '';
            };

            control = lib.mkOption {
              type = lib.types.str;
              default = "sufficient";
              description = "PAM control field for the gaze auth rule.";
            };

            simultaneous = lib.mkOption {
              type = lib.types.bool;
              default = false;
              description = ''
                Pass the simultaneous option to pam_gaze.so, which runs face
                authentication and the password prompt simultaneously, instead
                of sequential authentication.
              '';
            };

            retry = lib.mkOption {
              type = lib.types.bool;
              default = false;
              description = ''
                Add a second pam_gaze.so rule below the password module, giving
                face authentication one more attempt after a rejected password.
                Composes with either sequential or simultaneous mode. The retry
                rule stands down without using the camera when the first pass
                already decided the face was not a match.
              '';
            };

            order = lib.mkOption {
              type = lib.types.nullOr lib.types.int;
              default = null;
              example = lib.literalExpression ''
                config.security.pam.services.login.rules.auth.unix.order + 10
              '';
              description = ''
                Explicit `order` for the gaze auth rule. When null, the rule is
                placed ahead of both `pam_fprintd` and `pam_unix`. Set this to
                reorder gaze relative to another rule, offsetting from that
                rule's `order` rather than from a constant. Note that `rules`
                is an experimental nixpkgs option whose numbering can change
                between releases.
              '';
            };
          };

          config.rules.auth.gaze = lib.mkIf config.gaze.enable (
            let
              authRules = config.rules.auth;
              # Neither rule is guaranteed to exist for every PAM service (e.g.
              # plasmalogin defines neither), so `or null` avoids a missing-attribute error.
              unixOrder = authRules.unix.order or null;
              fprintdOrder = authRules.fprintd.order or null;
              fallbackOrder =
                if unixOrder == null then
                  (if fprintdOrder == null then 0 else fprintdOrder)
                else if fprintdOrder == null then
                  unixOrder
                else
                  lib.min unixOrder fprintdOrder;
            in
            {
              control = if walletLogin then "[success=1 default=ignore]" else config.gaze.control;
              modulePath = pamModule;
              args =
                lib.optional config.gaze.simultaneous "simultaneous"
                ++ lib.optional walletLogin "kde-login";
              order = if config.gaze.order != null then config.gaze.order else fallbackOrder - 10;
            }
          );

          # Keep handoff rules adjacent: failure skips KWallet and the success terminator;
          # success saves PAM_AUTHTOK without prompting through pam_unix.
          config.rules.auth.gazeWalletNologin = lib.mkIf walletLogin {
            order = gazeOrder - 2;
            control = "requisite";
            modulePath = "${pamPackage}/lib/security/pam_nologin.so";
          };
          config.rules.auth.gazeWalletFaillock = lib.mkIf walletLogin {
            order = gazeOrder - 1;
            control = "requisite";
            modulePath = "${pamPackage}/lib/security/pam_faillock.so";
            args = [ "preauth" ];
          };
          config.rules.auth.gazeWalletFallback = lib.mkIf walletLogin {
            order = gazeOrder + 1;
            control = "[success=2 default=ignore]";
            modulePath = "${pamPackage}/lib/security/pam_permit.so";
          };
          config.rules.auth.gazeWallet = lib.mkIf walletLogin {
            order = gazeOrder + 2;
            control = "optional";
            modulePath = walletModule;
          };
          config.rules.auth.gazeWalletSuccess = lib.mkIf walletLogin {
            order = gazeOrder + 3;
            control = "[success=done default=ignore]";
            modulePath = "${pamPackage}/lib/security/pam_permit.so";
          };
          # Run after the distro session stack has set up the user's session.
          # An included login stack may also call KWallet; it tolerates repeats.
          config.rules.session.gazeWallet = lib.mkIf walletLogin {
            order =
              10 + lib.foldl' lib.max 0 (
                map (rule: rule.order) (lib.attrValues (removeAttrs config.rules.session [ "gazeWallet" ]))
              );
            control = "optional";
            modulePath = walletModule;
            args = [ "auto_start" ];
          };

          config.rules.auth.gazeRetry = lib.mkIf (config.gaze.enable && config.gaze.retry) (
            let
              unixOrder = config.rules.auth.unix.order or null;
            in
            {
              control = config.gaze.control;
              modulePath = pamModule;
              args = [ "retry" ];
              order = if unixOrder == null then 20000 else unixOrder + 10;
            }
          );
        }
      )
    );
  };

  config = lib.mkIf cfg.enable (
    lib.mkMerge [
      {
        assertions = [
          {
            assertion = cfg.kde.loginScreenHandsFree -> cfg.kde.loginScreen;
            message = "services.gaze.kde.loginScreenHandsFree requires services.gaze.kde.loginScreen.";
          }
          {
            assertion = cfg.kde.faceMethod -> cfg.kde.lockScreen;
            message = "services.gaze.kde.faceMethod requires services.gaze.kde.lockScreen.";
          }
          {
            assertion =
              cfg.kde.faceMethod
              -> lib.versionAtLeast (pkgs.kdePackages.kscreenlocker.version or "0") "6.7.90";
            message = "services.gaze.kde.faceMethod requires Plasma 6.8 or later.";
          }
        ]
        ++ lib.optionals cfg.kde.unlockKwallet (
          [
            {
              assertion = cfg.kde.loginScreen;
              message = "services.gaze.kde.unlockKwallet requires services.gaze.kde.loginScreen.";
            }
          ]
          ++ lib.optionals cfg.kde.loginScreen (
            map (
              name:
              let
                pam = config.security.pam.services.${name};
              in
              {
                assertion =
                  !pam.gaze.enable
                  || (!pam.gaze.simultaneous && !pam.gaze.retry && pam.gaze.control == "sufficient");
                message = "services.gaze.kde.unlockKwallet requires sequential, sufficient Gaze auth without retry for ${name}.";
              }
            ) kdeLoginServices
          )
        );

        environment.systemPackages = [ cfg.package ];

        # Ships the com.gundulabs.Gaze system bus policy.
        services.dbus.packages = [ cfg.package ];

        # Enrollment and configuration changes are authorized via polkit.
        security.polkit.enable = true;

        systemd.services.gazed = {
          description = "Daemon for Gaze";
          # Mirrors packaging/systemd/gazed.service.
          after = [ "dbus.service" ];
          requires = [ "dbus.service" ];
          wantedBy = [ "multi-user.target" ];
          # Retry offline model downloads without hitting the start limit.
          startLimitIntervalSec = 0;
          environment = {
            XDG_CACHE_HOME = "/var/cache/gaze";
          }
          // lib.optionalAttrs (cfg.tpm.tcti != null) {
            TPM2TOOLS_TCTI = cfg.tpm.tcti;
          };
          serviceConfig = {
            Type = "dbus";
            BusName = "com.gundulabs.Gaze";
            ExecStart = "${cfg.package}/bin/gazed";
            TimeoutStartSec = "30min";
            Restart = "on-failure";
            RestartSec = 5;
            # 78 is gaze_core::cpu::EXIT_UNSUPPORTED_CPU (no AVX2), 77 a template-storage block.
            RestartPreventExitStatus = "78 77";
            StateDirectory = "gaze";
            StateDirectoryMode = "0700";
            CacheDirectory = "gaze";
            RuntimeDirectory = "gaze";
            RuntimeDirectoryMode = "0700";
            # Keep resume history until reboot.
            RuntimeDirectoryPreserve = "yes";
            UMask = "0077";
            LimitCORE = 0;
            NoNewPrivileges = true;
            PrivateTmp = true;
            ProtectSystem = "strict";
            InaccessiblePaths = [
              "/home"
              "/root"
            ];
            ProtectClock = true;
            ProtectHostname = true;
            ProtectKernelTunables = true;
            ProtectKernelModules = true;
            ProtectControlGroups = true;
            ProtectKernelLogs = true;
            RestrictNamespaces = true;
            RestrictRealtime = true;
            RestrictSUIDSGID = true;
            LockPersonality = true;
            SystemCallArchitectures = "native";
            # Only D-Bus (AF_UNIX), netlink, and IP for model downloads.
            RestrictAddressFamilies = [
              "AF_UNIX"
              "AF_NETLINK"
              "AF_INET"
              "AF_INET6"
            ];
            SystemCallFilter = "@system-service";
            SystemCallErrorNumber = "EPERM";
            # No ProtectProc: the SSH heuristic walks /proc/<pid>/environ up the
            # caller chain, which needs other processes visible.
            CapabilityBoundingSet = [
              "CAP_DAC_READ_SEARCH"
              "CAP_DAC_OVERRIDE"
            ];
            # The GUI's settings page rewrites config.toml through the daemon,
            # and the GDM face-login toggle writes a dconf database.
            ReadWritePaths = [
              "-/etc/gaze"
              "-/etc/dconf/db"
            ];
            # IR cameras need read/write access to their /dev/video* node, and
            # sealing template keys needs the TPM resource manager.
            SupplementaryGroups =
              [ "video" ]
              ++ lib.optional config.security.tpm2.enable config.security.tpm2.tssGroup;
          };
        };
      }

      {
        # mkIf must stay at the value level here to avoid infinite recursion.
        systemd.tmpfiles.rules = lib.mkIf cfg.mutableConfig [
          "d /etc/gaze 0755 root root -"
          "C /etc/gaze/config.toml 0644 root root - ${configFile}"
        ];
        environment.etc."gaze/config.toml" = lib.mkIf (!cfg.mutableConfig) {
          source = configFile;
        };
      }

      (lib.mkIf cfg.gui.enable {
        environment.systemPackages = [ cfg.gui.package ];
      })

      (lib.mkIf cfg.kde.lockScreen (
        let
          # nixpkgs generates these two slots from fprintd and p11, and replacing
          # the text of one would drop what it configured there.
          readerHasFingerprintSlot = config.services.fprintd.enable;
          p11HasSmartcardSlot = config.security.pam.p11.enable;
          smartcardRunsUpFront =
            lib.versionOlder (pkgs.kdePackages.kscreenlocker.version or "0") "6.7.90";

          # `pam_fprintd` occupies its slot for the full timeout. Sharing that slot
          # would delay whichever module runs second, so use a separate slot when possible.
          slot =
            if cfg.kde.faceMethod then
              "kde-face"
            else if readerHasFingerprintSlot && !p11HasSmartcardSlot && smartcardRunsUpFront then
              "kde-smartcard"
            else
              "kde-fingerprint";
          shareWithReader = slot == "kde-fingerprint" && readerHasFingerprintSlot;
        in
        {
          # This face-only slot cannot answer prompts; keep it sequential.
          # Run faillock/nologin first: success=done skips the rest of the auth stack.
          security.pam.services.${slot}.text = ''
            auth       requisite                      pam_nologin.so
            auth       requisite                      pam_faillock.so preauth
            auth       [success=done default=${
              if cfg.kde.faceMethod then "die" else "ignore"
            }]  ${cfg.package}/lib/security/pam_gaze.so
          ''
          + lib.optionalString shareWithReader ''
            auth       sufficient                     ${pkgs.fprintd}/lib/security/pam_fprintd.so
          ''
          + ''
            auth       required                       pam_deny.so

            account    required                       pam_permit.so
            password   required                       pam_deny.so
            session    required                       pam_permit.so
          '';

          # Otherwise, the interactive `kde` service could compete for the same camera claim.
          security.pam.services.kde.gaze.enable = lib.mkDefault false;
        }
      ))

      (lib.mkIf cfg.kde.systemSettings {
        environment.systemPackages = [ cfg.kde.settingsPackage ];
      })

      (lib.mkIf cfg.kde.loginScreen {
        security.pam.services.plasmalogin.gaze.enable = lib.mkDefault true;
        security.pam.services.sddm.gaze.enable = lib.mkDefault true;
      })

      (lib.mkIf cfg.kde.loginScreenHandsFree {
        # Pre-submit face auth requires plasma-login-manager!185.
        # As above, run gates before Gaze because success=done ends authentication.
        security.pam.services."plasmalogin-fingerprint".text =
          if cfg.kde.unlockKwallet then
            let
              walletModule = "${config.security.pam.services.plasmalogin.kwallet.package}/lib/security/pam_kwallet5.so";
            in
            ''
              auth       requisite                       ${pamPackage}/lib/security/pam_nologin.so
              auth       requisite                       ${pamPackage}/lib/security/pam_faillock.so preauth
              auth       [success=1 default=ignore]       ${pamModule} kde-login
              auth       requisite                       ${pamPackage}/lib/security/pam_deny.so
              auth       optional                        ${walletModule}

              account    include                         plasmalogin
              password   required                        ${pamPackage}/lib/security/pam_deny.so
              session    include                         plasmalogin
              session    optional                        ${walletModule} auto_start
            ''
          else ''
            auth       requisite                      pam_nologin.so
            auth       requisite                      pam_faillock.so preauth
            auth       [success=done default=ignore]  ${cfg.package}/lib/security/pam_gaze.so
            auth       required                       pam_deny.so

            account    include                        plasmalogin
            password   required                       pam_deny.so
            session    include                        plasmalogin
          '';
      })

      (lib.mkIf cfg.gnome.enable {
        environment.systemPackages = [ cfg.gnome.extensionPackage ];
        # The daemon reads the GDM face-login state out of the gdm dconf profile.
        systemd.services.gazed.path = [ pkgs.dconf ];
        # Expose the extension to GNOME Shell (and to the GDM greeter).
        environment.pathsToLink = [ "/share/gnome-shell" ];

        # Equivalent of packaging/gdm/00-gaze-defaults.
        programs.dconf.enable = true;
        programs.dconf.profiles =
          {
            gdm.databases = [
              {
                settings = {
                  "org/gnome/shell".enabled-extensions = [ gnomeExtensionUuid ];
                  "org/gnome/shell".disable-user-extensions = false;
                  "org/gnome/shell/extensions/gaze".enable-face-authentication =
                    cfg.gnome.gdmFaceLogin;
                };
              }
            ];
          }
          // lib.optionalAttrs cfg.gnome.enableForUsers {
            user.databases = [
              {
                settings = {
                  "org/gnome/shell".enabled-extensions = [ gnomeExtensionUuid ];
                  "org/gnome/shell/extensions/gaze".enable-face-authentication = true;
                };
              }
            ];
          };

        # Face-only PAM service, equivalent of packaging/pam/gdm-face.arch.
        security.pam.services."gdm-face".text = ''
          auth       required                     pam_env.so
          auth       requisite                    ${pamPackage}/lib/security/pam_faillock.so preauth
          auth       [success=2 auth_err=ignore default=1] ${cfg.package}/lib/security/pam_gaze.so
          auth       [default=die]                 ${pamPackage}/lib/security/pam_faillock.so authfail
          auth       requisite                    pam_deny.so
          auth       required                     ${pamPackage}/lib/security/pam_faillock.so authsucc
          auth       required                     pam_permit.so
          auth       optional                     ${pkgs.gnome-keyring}/lib/security/pam_gnome_keyring.so use_authtok

          account    required                     pam_nologin.so
          account    required                     pam_unix.so

          password   required                     pam_deny.so

          session    required                     pam_env.so conffile=/etc/pam/environment readenv=0
          session    required                     pam_unix.so
          session    required                     ${config.systemd.package}/lib/security/pam_systemd.so
          session    optional                     ${pkgs.gnome-keyring}/lib/security/pam_gnome_keyring.so auto_start
        '';
      })
    ]
  );
}
