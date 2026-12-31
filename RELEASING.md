# Releasing

Tag `main` with a `v*` tag, for example `git tag v0.1.0-alpha.1 && git push origin v0.1.0-alpha.1`.

`.github/workflows/release.yml` then builds `crouton-cli`, `crouton-daemon`, and
`crouton-app` for `aarch64-apple-darwin` (macos-14) and `x86_64-unknown-linux-gnu`
(ubuntu-22.04), and attaches one `crouton-<tag>-<target>.tar.gz` per target plus a
`.sha256` file to a GitHub Release. Tags containing `alpha`, `beta`, or `rc` are
published as prereleases. Running the workflow manually only builds the artifacts.

`crouton-license-signer` is never built or shipped; it stays an offline tool run from a checkout with a private key that is not in this repository.
