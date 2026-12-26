{
    inputs = {
        nixpkgs.url = "github:nixos/nixpkgs/nixos-26.05";
        flakelight.url = "github:nix-community/flakelight";
        rust-overlay = {
            url = "github:oxalica/rust-overlay";
            inputs.nixpkgs.follows = "nixpkgs";
        };
    };

    outputs = { flakelight, ... }@inputs: flakelight ./. {
        inherit inputs;
        systems = [
            "x86_64-linux"
            "aarch64-linux"
            "x86_64-darwin"
            "aarch64-darwin"
        ];
        nixpkgs.overlays = [ inputs.rust-overlay.overlays.default ];
        devShell.packages = pkgs:
            [
                (pkgs.rust-bin.stable.latest.default.override {
                    extensions = [ "rust-src" "clippy" "rustfmt" ];
                })
                pkgs.pkg-config
                pkgs.cargo-nextest
                pkgs.sqlite
                pkgs.nodejs
            ]
            ++ pkgs.lib.optionals pkgs.stdenv.isLinux [
                pkgs.wayland
                pkgs.libxkbcommon
                pkgs.libx11
                pkgs.libxcursor
                pkgs.libxi
                pkgs.libxrandr
                pkgs.fontconfig
                pkgs.freetype
            ];
        devShell.shellHook = pkgs:
            pkgs.lib.optionalString pkgs.stdenv.isLinux ''
                export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath [
                    pkgs.wayland
                    pkgs.libxkbcommon
                    pkgs.libx11
                    pkgs.libxcursor
                    pkgs.libxi
                    pkgs.libxrandr
                    pkgs.fontconfig
                    pkgs.freetype
                ]}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
            '';
    };
}
