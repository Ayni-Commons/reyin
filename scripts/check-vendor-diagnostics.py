#!/usr/bin/env python3
"""Check the vendored crates.

1. Every copy in vendor/ is the verified crates.io archive plus its exact patch: the archive
   in the local Cargo registry cache must have the SHA-256 recorded in provenance.json, and
   that archive with vendor/patches/<package>.patch applied must have the same files with the
   same content as the copy (file modes and empty directories are not compared).
   Reviewed pins recorded in provenance.json must match Cargo.lock.
2. Vendored GTK/GLib diagnostics, without native GTK libraries or devices. Copies preserve
   production dependencies. Upstream native integration dev-deps are omitted only in temporary
   host-unit-test copies; this is not a Linux GTK build.

`--copies-only` runs step 1 alone (no cargo build).
"""
from pathlib import Path
import hashlib
import os
import json
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
TOOLCHAIN = tomllib.loads((ROOT / 'rust-toolchain.toml').read_text())['toolchain']['channel']
CARGO = ['rustup', 'run', TOOLCHAIN, 'cargo']
WORKSPACE_PACKAGES = {
    (p['name'], p['version'], p['source'], p['checksum'])
    for p in tomllib.loads((ROOT / 'Cargo.lock').read_text())['package']
    if p.get('source', '').startswith('registry+')
}
CASES = {
    "boxed": ('#[derive(glib_macros::Boxed)] struct Example(u32);', 'requires #[boxed_type'),
    "enum_target": ('#[derive(glib_macros::Enum)] struct Example;', 'only supports enums'),
    "subclass": ('#[glib_macros::object_subclass] struct Example;', 'This macro should be used on `impl` block'),
    "variant": ('#[derive(glib_macros::Variant)] #[variant_enum(unknown)] enum Example { Value }', 'unknown type in #[variant_enum]'),
    "capture": ('fn example() { let _ = glib_macros::closure!(@unknown value => move || {}); }', 'Unknown keyword'),
    "watch": ('fn example() { let _ = glib_macros::closure!(@watch first, @watch second => move || {}); }', 'Only one `@watch`'),
    "template": ('#[derive(gtk3_macros::CompositeTemplate)] struct Example {}', 'requires #[template'),
    "child": ('#[derive(gtk3_macros::CompositeTemplate)] #[template(string = "<interface/>")] struct Example { #[template_child(unknown = "bad")] child: String }', 'unknown'),
}


def run(args, cwd, expected=None):
    result = subprocess.run([*CARGO, *args], cwd=cwd, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    if expected is None:
        if result.returncode:
            raise RuntimeError(result.stdout)
    elif result.returncode == 0 or expected not in result.stdout or 'proc macro panicked' in result.stdout or 'custom attribute panicked' in result.stdout:
        raise RuntimeError(f'Expected structured error {expected!r}:\n{result.stdout}')
    return result.stdout


def lock_production_dependencies(directory):
    # Narrow a copy of the production lock offline, then reject every registry
    # active package/checksum absent from that lock before executing any test build.
    # Cargo also locks unused optional dependencies of an isolated package; these
    # are not part of the resolved test graph and are not compiled.
    shutil.copyfile(ROOT / 'Cargo.lock', directory / 'Cargo.lock')
    metadata = json.loads(run(['metadata', '--quiet', '--offline', '--format-version', '1'], directory))
    resolved_ids = {node['id'] for node in metadata['resolve']['nodes']}
    active = {(p['name'], p['version']) for p in metadata['packages'] if p['id'] in resolved_ids}
    for package in tomllib.loads((directory / 'Cargo.lock').read_text())['package']:
        if package.get('source', '').startswith('registry+') and (package['name'], package['version']) in active:
            identity = (package['name'], package['version'], package['source'], package['checksum'])
            if identity not in WORKSPACE_PACKAGES:
                raise RuntimeError(f'Test resolution differs from production lock: {identity[:2]}')


def registry_archive(package):
    cargo_home = Path(os.environ.get('CARGO_HOME', Path.home() / '.cargo'))
    found = sorted((cargo_home / 'registry' / 'cache').glob(f'*/{package}.crate'))
    return found[0] if found else None


def tree_bytes(root):
    return {
        path.relative_to(root).as_posix(): path.read_bytes()
        for path in sorted(root.rglob('*'))
        if path.is_file() and not path.is_symlink()
    }


def check_copies():
    lock = tomllib.loads((ROOT / 'Cargo.lock').read_text())['package']
    for entry in json.loads((ROOT / 'vendor' / 'provenance.json').read_text()):
        package = entry['package']
        archive = registry_archive(package)
        if archive is None:
            # Cargo never fetches the archive of a patched crate. A copy marked "required" must
            # be checkable here (the archive is fetched once, by hand, when the copy is made);
            # the others are checked whenever their archive is in the cache.
            if entry.get('archive_check') == 'required':
                name, version = package.rsplit('-', 1)
                raise RuntimeError(
                    f'{package}.crate is not in the Cargo registry cache. Fetch it once with\n'
                    f'  curl -fsSL https://static.crates.io/crates/{name}/{package}.crate '
                    f'-o "${{CARGO_HOME:-$HOME/.cargo}}/registry/cache/index.crates.io-1949cf8c6b5b557f/{package}.crate"\n'
                    'and run this check again: it verifies the SHA-256 in vendor/provenance.json.')
            print(f'{package}: archive not in the local registry cache; copy check skipped', flush=True)
            continue
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        if digest != entry['sha256']:
            raise RuntimeError(f'{package}: registry archive SHA-256 {digest} differs from provenance.json')
        with tempfile.TemporaryDirectory(prefix='reyin-vendor-copy-') as scratch:
            with tarfile.open(archive, 'r:gz') as tar:
                tar.extractall(scratch, filter='data')
            upstream = Path(scratch) / package
            patch = ROOT / 'vendor' / 'patches' / f'{package}.patch'
            result = subprocess.run(['patch', '-s', '-p1', '-d', str(upstream), '-i', str(patch)],
                                    text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            if result.returncode:
                raise RuntimeError(f'{package}: the patch does not apply to the archive:\n{result.stdout}')
            want, have = tree_bytes(upstream), tree_bytes(ROOT / 'vendor' / package)
            if want != have:
                differ = sorted(set(want) ^ set(have)) + sorted(k for k in set(want) & set(have) if want[k] != have[k])
                raise RuntimeError(f'{package}: the copy is not archive + patch: {differ[:10]}')
        for pin in entry.get('reviewed_pins', []):
            locked = [p for p in lock if p['name'] == pin['package'] and p['version'] == pin['version']]
            if len(locked) != 1 or locked[0].get('checksum') != pin['checksum']:
                raise RuntimeError(f'{package}: reviewed pin {pin["package"]} {pin["version"]} is not in Cargo.lock with its checksum')
        print(f'{package}: archive SHA-256 verified; copy = archive + patch', flush=True)


def main():
    check_copies()
    if '--copies-only' in sys.argv[1:]:
        return
    print('Pinned toolchain: ' + TOOLCHAIN, flush=True)
    os.environ.setdefault('CARGO_TARGET_DIR', str(ROOT / 'target' / 'vendor-checks'))
    with tempfile.TemporaryDirectory(prefix='reyin-vendor-diagnostics-') as scratch:
        base = Path(scratch)
        packages = ['glib-macros-0.18.5', 'gtk3-macros-0.18.2', 'selectors-0.24.0']
        for name in packages:
            target = base / name
            shutil.copytree(ROOT / 'vendor' / name, target)
            manifest = target / 'Cargo.toml'
            content = re.sub(r'\[dev-dependencies\.[^\]]+\]\n(?:(?!\[).)*', '', manifest.read_text(), flags=re.S)
            manifest.write_text(content + '\n[workspace]\n')
            lock_production_dependencies(target)
            output = run(['test', '--manifest-path', str(manifest), '--lib', '--locked', '--offline'], base)
            print(name + ': ' + next(line for line in output.splitlines() if line.startswith('test result:')))
        # Empty GTK fixture supplies only a Cargo dependency name for crate lookup.
        # Invalid inputs must fail before any generated GTK runtime API is needed.
        fixture = base / 'fixture'
        (fixture / 'src' / 'bin').mkdir(parents=True)
        (fixture / 'gtk-stub' / 'src').mkdir(parents=True)
        (fixture / 'gtk-stub' / 'Cargo.toml').write_text('[package]\nname="diagnostic-gtk-fixture"\nversion="0.0.0"\nedition="2021"\n')
        (fixture / 'gtk-stub' / 'src' / 'lib.rs').write_text('// No runtime GTK API.\n')
        (fixture / 'Cargo.toml').write_text('[package]\nname="vendor-diagnostic-fixture"\nversion="0.0.0"\nedition="2021"\n[workspace]\n[dependencies]\nglib-macros={path="../glib-macros-0.18.5"}\ngtk3-macros={path="../gtk3-macros-0.18.2"}\ngtk={package="diagnostic-gtk-fixture",path="gtk-stub"}\n')
        (fixture / 'src' / 'main.rs').write_text('fn main() {}\n')
        lock_production_dependencies(fixture)
        for name, (source, expected) in CASES.items():
            (fixture / 'src' / 'bin' / f'{name}.rs').write_text(source + '\nfn main() {}\n')
            output = run(['check', '--bin', name, '--locked', '--offline'], fixture, expected)
            if name == 'watch' and 'Previous `@watch` found here' not in output:
                raise RuntimeError('Duplicate watch lost the second diagnostic')
            print(name + ': expected compiler diagnostic, no macro panic')


if __name__ == '__main__':
    main()
