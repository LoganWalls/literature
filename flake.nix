{
  description = "stacks - local literature library";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  outputs = { self, nixpkgs }:
    let
      systems = [ "aarch64-darwin" "x86_64-darwin" "x86_64-linux" "aarch64-linux" ];
      forAll = f: nixpkgs.lib.genAttrs systems (s: f nixpkgs.legacyPackages.${s});
    in {
      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [ cargo rustc clippy rustfmt rust-analyzer poppler-utils nodejs uv monolith ];
          # MinerU lives in a pinned uv project inside the repo (tools/mineru); the converter
          # runs it with `uv run --frozen`, which creates tools/mineru/.venv on first use.
          shellHook = ''
            root="$(git rev-parse --show-toplevel 2>/dev/null || pwd)"
            export STACKS_MINERU_PROJECT="$root/tools/mineru"
          '';
        };
      });
    };
}
