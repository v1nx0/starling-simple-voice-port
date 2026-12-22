"""Copies the crates Starling's Android game doesn't build into MOD/vendor (its build service has no network: a crate that
is only in the game's Cargo.lock fails to download there), unchanged but for Cargo.toml: no dev-dependencies, optional dependencies or features that need another missing crate.

    python -I tools/vendor.py CARGO_REGISTRY_SRC MOD
"""
import shutil, sys, tomllib
from pathlib import Path

# crate: (version, {feature: [...]}, {dependency: spec}, {target cfg: {dependency: spec}}); a None spec is a vendored crate.
CRATES = {
    "aes-gcm": ("0.10.3", {"default": ["aes", "alloc", "getrandom"], "aes": ["dep:aes"], "alloc": ["aead/alloc"],
                           "getrandom": ["aead/getrandom", "rand_core"], "rand_core": ["aead/rand_core"]},
                {"aead": '{ version = "0.5", default-features = false }', "aes": '{ version = "0.8", optional = true }',
                 "cipher": '"0.4"', "ctr": None, "ghash": None, "subtle": '{ version = "2", default-features = false }'}, {}),
    "ctr": ("0.9.2", {}, {"cipher": '"0.4.2"'}, {}),
    "ghash": ("0.5.1", {}, {"opaque-debug": '"0.3"', "polyval": None}, {}),
    "polyval": ("0.6.2", {}, {"cfg-if": '"1"', "opaque-debug": '"0.3"',
                              "universal-hash": '{ version = "0.5", default-features = false }'},
                {'cfg(any(target_arch = "aarch64", target_arch = "x86_64", target_arch = "x86"))': {"cpufeatures": '"0.2"'}}),
    "nnnoiseless": ("0.5.2", {}, {"easyfft": None, "once_cell": '"1.9.0"'}, {}),
    "easyfft": ("0.4.2", {"default": ["fallible"], "fallible": [], "const-realfft": []},
                {"array-init": None, "generic_singleton": None, "num-complex": None, "realfft": None, "rustfft": None}, {}),
    "generic_singleton": ("0.5.3", {}, {"anymap3": None, "parking_lot": '"0.12.1"'}, {}),
    "anymap3": ("1.1.0", {"default": ["std"], "std": []}, {}, {}),
    "array-init": ("2.1.0", {}, {}, {}),
    "realfft": ("3.5.1", {"default": ["rustfft/default"]}, {"rustfft": None}, {}),
    "rustfft": ("6.4.1", {"default": ["avx", "sse", "neon"], "avx": [], "sse": [], "neon": [], "wasm_simd": []},
                {"num-complex": None, "num-integer": None, "num-traits": '"0.2"', "primal-check": None,
                 "strength_reduce": None, "transpose": None}, {}),
    "num-complex": ("0.4.6", {"default": ["std"], "std": ["num-traits/std"]},
                    {"num-traits": '{ version = "0.2.18", default-features = false }'}, {}),
    # num-traits' `i128` feature is empty and left out: the game builds num-traits without it, and another feature set
    # would build the game's own crates again beside the mod.
    "num-integer": ("0.1.47", {"default": ["std"], "std": ["num-traits/std"], "i128": []},
                    {"num-traits": '{ version = "0.2.11", default-features = false }'}, {}),
    "rusty-opus": ("1.2.1", {"profile": [], "research": []}, {}, {}),
    "primal-check": ("0.3.4", {}, {"num-integer": None}, {}),
    "strength_reduce": ("0.2.4", {}, {}, {}),
    "transpose": ("0.2.3", {}, {"num-integer": None, "strength_reduce": None}, {}),
}

registry, mod = Path(sys.argv[1]), Path(sys.argv[2])
for name, (version, features, deps, targets) in CRATES.items():
    source, into = registry / f"{name}-{version}", mod / "vendor" / name
    original = tomllib.loads((source / "Cargo.toml").read_text(encoding="utf-8"))
    if original["package"].get("build") or (source / "build.rs").is_file():
        sys.exit(f"{name}: has a build script, which the service refuses")
    # Required dependencies must all be named above, or the crate would not be the one the PC mod builds.
    needed = {k for k, v in original.get("dependencies", {}).items() if not (isinstance(v, dict) and v.get("optional"))}
    if needed - set(deps):
        sys.exit(f"{name}: needs {needed - set(deps)}")
    into.mkdir(parents=True, exist_ok=True)
    shutil.copytree(source / "src", into / "src", dirs_exist_ok=True)
    for file in source.iterdir():
        if file.is_file() and (file.name.upper().startswith(("LICENSE", "COPYING", "NOTICE")) or file.name == "README.md"):
            shutil.copy2(file, into / file.name)
    package = original["package"]
    lines = ["[package]", f'name = "{name}"', f'version = "{version}"', f'edition = "{package.get("edition", "2015")}"',
             f'license = "{package["license"]}"', "publish = false", "autobins = false", ""]
    lines += ["[lib]", f'name = "{name.replace("-", "_")}"', 'path = "src/lib.rs"', ""]
    if features:
        lines += ["[features]", *(f"{k} = {str(v).replace(chr(39), chr(34))}" for k, v in features.items()), ""]
    said = lambda table: [f'{k} = {v or "{ path = " + chr(34) + "../" + k + chr(34) + " }"}' for k, v in table.items()]
    lines += ["[dependencies]", *said(deps)]
    for target, table in targets.items():
        lines += ["", f"[target.'{target}'.dependencies]", *said(table)]
    (into / "Cargo.toml").write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
print(f"{len(CRATES)} crates in {mod / 'vendor'}")
