# EWM's compositor module, built from the checkout SRC with EWM's own recipe,
# and wl-clipboard, a Wayland client other than the editor.
#
# The module is loaded into the Neomacs process, so it is built against the
# nixpkgs that LOCK, Neomacs's flake.lock, pins: one process, one glibc.
{ src, lock }:
let
  nodes = (builtins.fromJSON (builtins.readFile (/. + lock))).nodes;
  locked = nodes.${nodes.root.inputs.nixpkgs}.locked;
  nixpkgs = builtins.fetchTarball {
    url = "https://github.com/${locked.owner}/${locked.repo}/archive/${locked.rev}.tar.gz";
    sha256 = locked.narHash;
  };
  pkgs = import nixpkgs { overlays = [ (import (/. + src + "/nix/overlay.nix")) ]; };
in
pkgs.symlinkJoin {
  name = "ewm-test-session";
  paths = [
    (builtins.head pkgs.ewm.packageRequires)
    pkgs.wl-clipboard
  ];
}
