# CI images

`rust-toolchain.toml` pins the Rust compiler channel.
`scripts/ci/dev-image.sh` derives the `geotrace-dev` and `geotrace-sdk-dev` tags from that channel and a digest of their build inputs (`rust-<channel>-<digest>`).
`ci/images.toml` pins the `armv7` cross base image by digest, and `Cross.toml` selects `ghcr.io/crambl/geotrace-cross-armv7:latest`.

Pull request jobs build and test a local `:candidate` image whenever an image definition changes.
Merges to `trunk` publish changed image families to GHCR (`ghcr.io/crambl/...`) via `.github/workflows/ci-images.yml`.
Consumer jobs fall back to a local build when pulling a published tag fails.
