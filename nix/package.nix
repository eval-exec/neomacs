{
  crane,
  pkgs,
  rustToolchain,
  source,
  version,
  wpeWebkit,
}:
let
  inherit (pkgs) lib;
  gnuEmacsVersion =
    (builtins.fromTOML (builtins.readFile (source + "/parity-reference.toml"))).emacs_version;
  craneLib = (crane.mkLib pkgs).overrideToolchain rustToolchain;
  cargoSrc = craneLib.cleanCargoSource source;
  productionCapabilities = import ./production-capabilities.nix {
    inherit lib pkgs source;
  };
  dependencies = import ./dependencies.nix {
    inherit lib pkgs wpeWebkit;
  };
  cargoPackages = [
    "-p"
    "neomacs"
  ];
  cargoFeatures = map (feature: "neomacs/${feature}") productionCapabilities.cargoFeatures;
  cargoFeatureArgs = lib.optionals (cargoFeatures != [ ]) [
    "--features"
    (lib.concatStringsSep "," cargoFeatures)
  ];
  cargoBuildArgs = lib.concatStringsSep " " (cargoPackages ++ cargoFeatureArgs);
  runtimeLibs = dependencies.productionBuildInputs productionCapabilities;
  videoEnabled = builtins.elem "video" productionCapabilities.cargoFeatures;
  gstreamerRuntime = import ./gstreamer-runtime.nix {
    inherit lib pkgs;
    pluginInputs = dependencies.videoPluginInputs;
  };
  commonArgs = {
    pname = "neomacs";
    inherit version;
    src = cargoSrc;
    strictDeps = true;
    cargoExtraArgs = cargoBuildArgs;
    # Use the same shipping profile for cached dependencies, the product,
    # and xtask's matching portable dump.
    env = {
      CARGO_PROFILE = "release";
      NEOMACS_BUILD_PROFILE = "release";
    };
    nativeBuildInputs = [
      rustToolchain
      pkgs.binutils
      pkgs.pkg-config
      pkgs.texinfo
      pkgs.llvmPackages.clang
      pkgs.makeWrapper
    ]
    ++ lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
      # xtask's fresh-build pipeline re-signs role binaries after patching
      # the pdump fingerprint. sigtool supplies codesign in the sandbox.
      pkgs.darwin.sigtool
    ];
    buildInputs = runtimeLibs;
    doCheck = false;
  };
  cargoArtifacts = craneLib.buildDepsOnly (
    commonArgs
    // {
      # Keep dependency artifacts stable across commits. Let buildDepsOnly
      # synthesize its dummy source to avoid import-from-derivation.
      version = "0.0.0";
    }
  );
  hostEmulator = pkgs.stdenv.hostPlatform.emulator pkgs.buildPackages;
  fingerprintRunner = lib.optionalString (hostEmulator != null) "${hostEmulator} ";
  # Do not override VK_DRIVER_FILES, VK_ADD_DRIVER_FILES,
  # __EGL_VENDOR_LIBRARY_DIRS, or GBM_BACKENDS_PATH in the installed wrapper:
  # Nixpkgs' vulkan-loader (-DSYSCONFDIR=/run/opengl-driver/share), libglvnd,
  # and mesa-libgbm already discover host NixOS drivers (including proprietary
  # NVIDIA) and standard FHS paths without duplicating GPUs, replacing FHS
  # search paths on non-NixOS hosts, or leaking overrides into Emacs
  # subprocesses. On NixOS, follow the host's nixpkgs (`inputs.neomacs.inputs.
  # nixpkgs.follows = "nixpkgs"`) so the packaged binary's glibc matches
  # `/run/opengl-driver` (issue #1413).
  linuxWrapArgs =
    lib.optionals (pkgs.stdenv.hostPlatform.isLinux && videoEnabled) [
      "--set-default"
      "GST_PLUGIN_SYSTEM_PATH_1_0"
      gstreamerRuntime.pluginSystemPath
      "--set-default"
      "GST_PLUGIN_SCANNER_1_0"
      gstreamerRuntime.pluginScanner
    ]
    ++
      lib.optionals
        (pkgs.stdenv.hostPlatform.isLinux && builtins.elem "webview" productionCapabilities.cargoFeatures)
        [
          "--set-default"
          "WPE_BACKEND_LIBRARY"
          "${pkgs.libwpe-fdo}/lib/libWPEBackend-fdo-1.0.so"
          "--set-default"
          "GIO_MODULE_DIR"
          "${pkgs.glib-networking}/lib/gio/modules"
          "--prefix"
          "PATH"
          ":"
          "${
            lib.makeBinPath [
              pkgs.bubblewrap
              pkgs.xdg-dbus-proxy
            ]
          }:${wpeWebkit}/libexec/wpe-webkit-2.0"
        ];
  wrapArgs =
    lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
      "--prefix"
      "LD_LIBRARY_PATH"
      ":"
      "\"${pkgs.lib.makeLibraryPath runtimeLibs}\""
    ]
    ++ [
      "--set-default"
      "RUST_LOG"
      "info"
      "--set-default"
      "NEOMACS_RUNTIME_ROOT"
      "\"$out/share/neomacs\""
    ]
    ++ linuxWrapArgs;
in
craneLib.buildPackage (
  commonArgs
  // {
    # The flake is already a content-addressed, Git-filtered source tree. The
    # full tree is required for Lisp/runtime assets; Cargo-only filtering is
    # used solely for the dependency derivation above.
    src = source;
    inherit cargoArtifacts;

    nativeBuildInputs =
      commonArgs.nativeBuildInputs
      ++ lib.optionals pkgs.stdenv.hostPlatform.isLinux [
        pkgs.patchelf
      ];

    # A dumped build environment can turn build-only inputs into runtime
    # dependencies even when the executable never links them. Let Nix's
    # output reference scan reject that regression after fixup hooks run.
    disallowedReferences = [
      rustToolchain
      cargoArtifacts
      cargoSrc
      source
      pkgs.stdenv.cc
      pkgs.llvmPackages.clang
      pkgs.pkg-config
      pkgs.binutils
      pkgs.texinfo
    ];

    postBuild = ''
      cargo xtask fresh-build --profile release --skip-build
    '';

    postInstall = ''
      mkdir -p "$out/share/neomacs"
      cp -r lisp "$out/share/neomacs/"
      cp -r etc "$out/share/neomacs/"
      cp -r info "$out/share/neomacs/"
      chmod -R u+w "$out/share/neomacs"
      # Standard Info readers discover the same package-owned manuals that
      # Neomacs loads through NEOMACS_RUNTIME_ROOT.
      ln -s neomacs/info "$out/share/info"

      # GNU Emacs installs this version-independent site-lisp root.
      # Nixpkgs' emacsPackagesFor wrapper composes its generated site-start
      # with the wrapped editor's original file at this exact path.
      mkdir -p "$out/share/emacs/site-lisp"
      printf '%s\n' \
        ';;; site-start.el --- Nix Emacs package compatibility  -*- lexical-binding: t; -*-' \
        ';;; Commentary:' \
        ';; Neomacs runtime paths are configured by its executable wrapper.' \
        ';;; Code:' \
        ';;; site-start.el ends here' \
        > "$out/share/emacs/site-lisp/site-start.el"
      printf '%s\n' \
        ';;; subdirs.el --- Nix Emacs package compatibility  -*- lexical-binding: t; -*-' \
        > "$out/share/emacs/site-lisp/subdirs.el"

      mkdir -p \
        "$out/share/applications" \
        "$out/share/icons" \
        "$out/share/man"
      ${lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
        bash scripts/install-linux-desktop-assets.sh "$out"
      ''}

      final_pdump="target/release/neomacs.pdump"
      if [ ! -f "$final_pdump" ]; then
        echo "missing final pdump image: $final_pdump" >&2
        exit 1
      fi
      fingerprint="$(${fingerprintRunner}$out/bin/neomacs --fingerprint | tr -d '[:space:]')"
      if ! [[ "$fingerprint" =~ ^[[:xdigit:]]{64}$ ]]; then
        echo "invalid final pdump fingerprint: $fingerprint" >&2
        exit 1
      fi
      install -m 0644 "$final_pdump" "$out/bin/neomacs.pdump"
      install -m 0644 "$final_pdump" "$out/bin/neomacs-$fingerprint.pdump"

      ln -s neomacs "$out/bin/emacs"
      ln -s neomacs "$out/bin/emacs-${gnuEmacsVersion}"
      ln -s neomacsclient "$out/bin/emacsclient"

      wrapProgram "$out/bin/neomacs" \
        ${lib.concatStringsSep " \\\n        " wrapArgs}
    '';

    postFixup = lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
      # Standard fixup shrinks search paths to DT_NEEDED libraries. Add the
      # complete runtime set afterward so executable-local dlopen still works
      # without exporting package library paths to every child process.
      test -x "$out/bin/.neomacs-wrapped"
      # Keep the executable's private libraries ahead of caller LD paths,
      # preserving the old wrapper's priority without changing child envs.
      patchelf --force-rpath --add-rpath "${pkgs.lib.makeLibraryPath runtimeLibs}" "$out/bin/.neomacs-wrapped"
    '';

    setupHook = ./setup-hook.sh;

    passthru = {
      inherit gnuEmacsVersion gstreamerRuntime productionCapabilities;
    };

    meta = {
      description = "GPU-accelerated Emacs-compatible editor written in Rust";
      homepage = "https://github.com/eval-exec/neomacs";
      license = lib.licenses.gpl3Plus;
      mainProgram = "neomacs";
      # The wgpu/WPE backends build on Linux and macOS only; mirrors the
      # `systems` list in flake.nix.
      platforms = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
    };
  }
)
