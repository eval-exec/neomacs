{
  lib,
  pkgs,
  wpeWebkit,
}:
let
  baseBuildInputs =
    with pkgs;
    [
      ncurses
      gnutls
      zlib
      libxml2
      fontconfig
      freetype
      harfbuzz
      cairo
      pango
      glib
      libsoup_3
      glib-networking
      libjpeg
      libtiff
      giflib
      libpng
      librsvg
      libwebp
      poppler
      dbus
      sqlite
      tree-sitter
      gmp
    ]
    ++ lib.optionals pkgs.stdenv.hostPlatform.isLinux (
      with pkgs;
      [
        # Rust dependencies may link C++ libraries even though Neomacs itself
        # is Rust. Keep libstdc++ in both the package and development runtime
        # closure so freshly linked bootstrap executables are runnable.
        stdenv.cc.cc.lib
        libotf
        alsa-lib
        libselinux
        # One GPU loader is a hard package dependency. Nix has no
        # alternative, so both loaders are on the production rpath.
        # `mesa` below supplies llvmpipe and lavapipe for a GPU-less VM.
        libGL
        vulkan-loader
        libxkbcommon
        # Image color subrs dlopen liblcms2.so.2 and return None when it is
        # absent. The package rpath is what makes that open succeed;
        # DT_NEEDED does not mention it.
        lcms2
        mesa
        libdrm
        libgbm
        wayland
        wayland-protocols
        libx11
        libxpm
        libxcursor
        libxfixes
        # display_scale opens libXrender.so.1 for the subpixel order.
        # Absence leaves that order UNKNOWN, so this is the Nix form of
        # the package Recommends, present on the production rpath.
        libxrender
        libxrandr
        libxi
        libxinerama
      ]
    );

  # GStreamer discovers these packages dynamically through its plug-in
  # catalog.  Keep the catalog closure distinct from linked video libraries
  # so wrappers can declare precisely what the runtime loader may scan.
  videoPluginInputs =
    with pkgs;
    [
      gst_all_1.gstreamer
      gst_all_1.gst-plugins-base
      gst_all_1.gst-plugins-good
      gst_all_1.gst-plugins-bad
      gst_all_1.gst-plugins-ugly
      gst_all_1.gst-libav
      gst_all_1.gst-plugins-rs
      # GStreamer 1.28 merged the VA-API elements into gst-plugins-bad, and
      # nixpkgs removed the separate `gst_all_1.gst-vaapi` attribute rather
      # than aliasing it ("not an in-place upgrade").  The plugin set above
      # already carries it -- gst-plugins-bad-1.28 ships libgstva.so and
      # libgstva-1.0.so -- so listing it separately would only break
      # evaluation against the newer nixpkgs.
    ];

  videoBuildInputs =
    videoPluginInputs
    ++ lib.optionals pkgs.stdenv.hostPlatform.isLinux (
      with pkgs;
      [
        libva
      ]
    );

  # Weston 16's pixman renderer caches wl_shm_buffer_get_data() in a
  # pixman_image at attach; a client growing its shm pool makes
  # wayland-server mremap the mapping (MREMAP_MAYMOVE), and the cached image
  # then reads unmapped memory on the next repaint -- the compositor dies with
  # SIGSEGV in fast_composite_scaled_bilinear and every client loses its
  # connection (real-GUI: decorated fullscreen at scale 2).  CI builds Weston
  # from the pinned tarball and applies the same patch in
  # scripts/ci/setup-weston.sh; patching the shell's Weston keeps local GUI
  # runs on the same compositor behavior.
  westonPatched = pkgs.weston.overrideAttrs (old: {
    patches =
      (old.patches or [ ])
      ++ [ ../scripts/ci/patches/weston-16.0.0-pixman-shm-pool-resize.patch ];
  });

  webviewBuildInputs = lib.optionals pkgs.stdenv.hostPlatform.isLinux (
    assert lib.assertMsg (wpeWebkit != null) "Linux webview dependencies require a WPE package";
    [
      wpeWebkit
      pkgs.libwpe
      pkgs.libwpe-fdo
      pkgs.bubblewrap
      pkgs.xdg-dbus-proxy
    ]
  );
in
{
  inherit
    baseBuildInputs
    videoBuildInputs
    videoPluginInputs
    webviewBuildInputs
    ;

  # Development exposes every optional native capability plus the patched
  # Weston compositor used by local/CI Wayland GUI tests. Distribution
  # packages select capabilities using the typed production policy.
  developmentBuildInputs =
    baseBuildInputs
    ++ videoBuildInputs
    ++ webviewBuildInputs
    ++ lib.optionals pkgs.stdenv.hostPlatform.isLinux [ westonPatched ];

  productionBuildInputs =
    capabilities:
    baseBuildInputs
    ++ lib.optionals (builtins.elem "video" capabilities.cargoFeatures) videoBuildInputs
    ++ lib.optionals (builtins.elem "webview" capabilities.cargoFeatures) webviewBuildInputs;
}
