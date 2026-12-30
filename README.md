# cargo-collect

A Cargo subcommand for recursive download of crates and thier dependencies from crates.io.

## Description

`cargo-collect` can be used to download a gzipped archive of given crate, in the exact form that it was uploaded to crates.io.

This can be useful for a variety of things, such as:
 - download the crates to upload to third party registry with [cargo-upload](https://github.com/TalRoni/cargo-upload).
 - security auditing of crates (esp. when a crate repository is missing).
 - reproducing a bug that only occurs in uploaded versions of your crate.

## Installation
`cargo-collect` can be installed with `cargo install`
```bash
$ cargo install cargo-collect
```
crates.io has version 0.1.2. To install the current code from this repository instead, run:
```bash
$ cargo install --locked --git https://github.com/TalRoni/cargo-collect
```
This shall put the cargo-collect executable in your Cargo binary directory (e.g. ~/.cargo/bin), which hopefully is in your $PATH.

## Usage
To download the newest version of foo crate and its dependencies, do this:
```bash
$ cargo collect -n foo --output /path/to/output/folder
```
Without `--output`, the files go to a folder named `deps`. To choose the version, add a
[version requirement](https://docs.rs/semver/latest/semver/struct.VersionReq.html):
```bash
$ cargo collect -n foo -v '^1.0' --output /path/to/output/folder
```
If a crate cannot be downloaded, the other downloads still finish. At the end, the command lists every
failed crate with the cause and exits with a non-zero code. In the output folder,
`<name>-<version>.notfound` marks a crate that the server refused with status 403 or 404, and
`<name>-<version>.badsha256` marks one with a wrong checksum. A later successful download of the same
version removes these files.

For more detailed usage instructions, run `cargo collect --help`.

## License
cargo-collect is licensed under the terms of the GNU GENERAL PUBLIC LICENSE Version 3


