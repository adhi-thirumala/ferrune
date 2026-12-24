{
  description = "Ferrune development environment";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  # nixpkgs-unstable dropped x86_64-darwin; the 26.05-darwin branch still
  # supports it and is used for the x86_64-darwin devShell only.
  inputs.nixpkgs-darwin.url = "github:NixOS/nixpkgs/nixpkgs-26.05-darwin";

  outputs = { nixpkgs, nixpkgs-darwin, ... }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      lib = nixpkgs.lib;
      pkgsFor = system:
        if system == "x86_64-darwin"
        then import nixpkgs-darwin { inherit system; }
        else nixpkgs.legacyPackages.${system};
    in {
      devShells = lib.genAttrs systems (system:
        let
          pkgs = pkgsFor system;
          inherit (pkgs) lib;
        in
        if pkgs.stdenv.hostPlatform.isLinux then
          let
            # LiveKit's bundled libc++ requires Clang 21 or newer.
            mkShell = pkgs.mkShell.override { stdenv = pkgs.clangStdenv; };
            inherit (pkgs.gst_all_1) gstreamer gst-plugins-base;
            plugins = with pkgs.gst_all_1; [
              # The core elements are in the library output, not the default (tools) one.
              gstreamer.out
              gst-plugins-base
              gst-plugins-good
              gst-plugins-bad
              gst-libav
              pkgs.pipewire
            ];
            # Rune and WebRTC open these by soname rather than linking them.
            runtimeLibs = with pkgs; [
              wayland libxkbcommon libxcb libx11
              libxcomposite libxdamage libxext libxfixes libxrandr
              vulkan-loader libglvnd libdrm libgbm libva
              fontconfig icu
              alsa-lib libpulseaudio libopus pipewire
              glib gstreamer gst-plugins-base
            ];
          in {
            default = mkShell {
              packages = with pkgs; [
                rustPlatform.bindgenHook pkg-config cmake
                xdg-utils nfpm act
              ] ++ lib.optional pkgs.stdenv.hostPlatform.isx86_64 pkgs.nasm;

              buildInputs = with pkgs; [ linuxHeaders glib libx11 libva ];

              NIX_CFLAGS_LINK = "--ld-path=${pkgs.wild}/bin/ld.wild";
              NIX_LDFLAGS = "-rpath ${lib.makeLibraryPath runtimeLibs}";
              GST_PLUGIN_SYSTEM_PATH_1_0 = lib.makeSearchPath "lib/gstreamer-1.0" plugins;
            };
          }
        else {
          # mkShellNoCC keeps Nix's clang off PATH/CC so webrtc-sys finds
          # Xcode Command Line Tools' compiler and clang_rt.osx.
          default = pkgs.mkShellNoCC {
            packages = with pkgs; [
              cmake pkg-config act
            ] ++ lib.optional pkgs.stdenv.hostPlatform.isx86_64 pkgs.nasm;
          };
        });
    };
}
