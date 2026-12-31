"""Reject UI/platform/math-framework/datetime/copyleft crates in dopesheet-core."""

from pathlib import Path
import subprocess
import sys

FORBIDDEN_PREFIXES = (
    "egui",
    "eframe",
    "emath",
    "epaint",
    "accesskit",
    "winit",
    "wgpu",
    "gpui",
    "open-gpui",
    "imgui",
    "dear-imgui",
    "glam",
    "nalgebra",
    "cgmath",
    "chrono",
    "time",
    "jiff",
    "serde_json",
    "rayon",
    "tokio",
    "async-std",
)

FORBIDDEN_LICENSES = ("GPL", "LGPL", "AGPL", "EPL", "MPL")


def check_profile(repo_root: Path, extra_args: list[str], label: str) -> int:
    cmd = [
        "cargo",
        "tree",
        "--package",
        "dopesheet-core",
        "--target",
        "all",
        "--edges",
        "normal,build",
        "--prefix",
        "none",
        "--format",
        "{p} || {l}",
        *extra_args,
    ]
    result = subprocess.run(
        cmd,
        cwd=repo_root,
        check=True,
        stdout=subprocess.PIPE,
        text=True,
    )
    leaked_pkgs: list[str] = []
    bad_licenses: list[str] = []
    for raw in result.stdout.splitlines():
        line = raw.strip()
        if not line:
            continue
        parts = line.split(" || ", 1)
        pkg = parts[0].split()[0]
        lic = parts[1] if len(parts) > 1 else ""
        if any(
            pkg == fw or pkg.startswith((fw + "-", fw + "_"))
            for fw in FORBIDDEN_PREFIXES
        ):
            leaked_pkgs.append(pkg)
        if lic and not ("MIT" in lic or "Apache-2.0" in lic or "Unicode-3.0" in lic):
            if any(bad in lic for bad in FORBIDDEN_LICENSES):
                bad_licenses.append(f"{pkg} ({lic})")

    if leaked_pkgs or bad_licenses:
        if leaked_pkgs:
            print(
                f"[{label}] Forbidden dependencies in dopesheet-core: "
                + ", ".join(sorted(set(leaked_pkgs))),
                file=sys.stderr,
            )
        if bad_licenses:
            print(
                f"[{label}] Forbidden copyleft licenses in dopesheet-core: "
                + ", ".join(sorted(set(bad_licenses))),
                file=sys.stderr,
            )
        return 1

    print(f"[{label}] dopesheet-core dependency boundary passed.")
    return 0


def main() -> int:
    repo_root = Path(__file__).resolve().parent.parent
    rc = 0
    rc |= check_profile(
        repo_root, ["--no-default-features", "--features", "eval"], "eval-only"
    )
    rc |= check_profile(
        repo_root,
        ["--no-default-features", "--features", "eval,binary"],
        "eval+binary",
    )
    for features in ("edit", "edit,binary", "edit,nle,binary"):
        rc |= check_profile(
            repo_root,
            ["--no-default-features", "--features", features],
            features.replace(",", "+"),
        )
    rc |= check_profile(repo_root, ["--all-features"], "all-features")
    return rc


if __name__ == "__main__":
    raise SystemExit(main())
