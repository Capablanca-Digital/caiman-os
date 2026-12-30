#!/usr/bin/env python3
"""W0 trial: turn a container image into the disk of a worker.

    image-to-disk.py IMAGE OUT.img [--slack-mib N]

Fetches IMAGE (docker.io/library/nginx:1.27, public.ecr.aws/..., any
registry that speaks the OCI distribution protocol and gives anonymous
pulls), checks every blob against its digest, lays the layers one over
another the way the image format says, and writes an ext4 file with
`mke2fs -d`. What the image says to run goes in /.caiman/config.json,
where caiman-init reads it.

Nothing from the image is ever run here. A layer is somebody else's tar
file: an entry that would land outside the root is refused, and device
nodes are left out (the guest has its own /dev).

A tool of the trial, standard library only. Run as root, so that the
files keep their owners. Needs mke2fs (e2fsprogs).
"""
import hashlib, json, os, re, shutil, subprocess, sys, tarfile, tempfile, urllib.error, urllib.request

ACCEPT = ", ".join([
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.v2+json",
])


def parse(ref):
    """registry host, repository, tag or digest."""
    first, _, rest = ref.partition("/")
    if rest and ("." in first or ":" in first or first == "localhost"):
        host, name = first, rest
    else:
        host, name = "docker.io", ref
    if host == "docker.io":
        host = "registry-1.docker.io"
        if "/" not in name:
            name = "library/" + name
    if "@" in name:
        name, _, want = name.partition("@")
    elif ":" in name.rsplit("/", 1)[-1]:
        name, _, want = name.rpartition(":")
    else:
        want = "latest"
    return host, name, want


class Registry:
    def __init__(self, host, name):
        self.host, self.name, self.token = host, name, None

    def _open(self, url, accept=None):
        headers = {"User-Agent": "caiman-w0"}
        if accept:
            headers["Accept"] = accept
        if self.token:
            headers["Authorization"] = "Bearer " + self.token
        return urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=120)

    def get(self, path, accept=None):
        url = f"https://{self.host}/v2/{self.name}/{path}"
        try:
            return self._open(url, accept)
        except urllib.error.HTTPError as e:
            if e.code != 401 or self.token:
                raise
            asked = dict(re.findall(r'(\w+)="([^"]*)"', e.headers.get("WWW-Authenticate", "")))
            if "realm" not in asked:
                raise
            scope = asked.get("scope", f"repository:{self.name}:pull")
            with urllib.request.urlopen(f"{asked['realm']}?service={asked.get('service', '')}&scope={scope}", timeout=60) as r:
                answer = json.load(r)
            self.token = answer.get("token") or answer.get("access_token")
            return self._open(url, accept)

    def blob(self, digest, to):
        algo, _, want = digest.partition(":")
        if algo != "sha256":
            sys.exit(f"{digest}: only sha256 digests are taken")
        h, size = hashlib.sha256(), 0
        with self.get("blobs/" + digest) as r, open(to, "wb") as f:
            while True:
                piece = r.read(1 << 20)
                if not piece:
                    break
                h.update(piece)
                f.write(piece)
                size += len(piece)
        if h.hexdigest() != want:
            sys.exit(f"{digest}: what came is {h.hexdigest()}, not that")
        return size


def inside(root, name):
    """Where an entry lands, or None if that is not under root."""
    parts = [p for p in name.split("/") if p not in ("", ".")]
    if not parts or ".." in parts:
        return None
    parent = os.path.realpath(os.path.join(root, *parts[:-1]))
    if parent != root and not parent.startswith(root + os.sep):
        return None
    return os.path.join(parent, parts[-1])


def gone(path):
    if os.path.isdir(path) and not os.path.islink(path):
        shutil.rmtree(path)
    elif os.path.lexists(path):
        os.unlink(path)


def lay(root, layer):
    """One layer over what is there, whiteouts and all."""
    left_out = 0
    with tarfile.open(layer) as tar:
        for m in tar:
            where = inside(root, m.name)
            if where is None:
                if m.name.strip("./"):
                    sys.exit(f"layer entry {m.name!r} would land outside the image: refused")
                continue
            base = os.path.basename(where)
            if base == ".wh..wh..opq":          # everything under this directory, from below, goes
                d = os.path.dirname(where)
                for name in os.listdir(d) if os.path.isdir(d) else []:
                    gone(os.path.join(d, name))
                continue
            if base.startswith(".wh."):          # this one name, from below, goes
                gone(os.path.join(os.path.dirname(where), base[4:]))
                continue
            if m.ischr() or m.isblk():
                left_out += 1
                continue
            if os.path.lexists(where) and not (m.isdir() and os.path.isdir(where) and not os.path.islink(where)):
                gone(where)
            m.name = os.path.relpath(where, root)
            tar.extract(m, root, filter="tar")
    return left_out


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    slack = 256
    for i, a in enumerate(sys.argv):
        if a == "--slack-mib":
            slack = int(sys.argv[i + 1])
            args.remove(sys.argv[i + 1])
    if len(args) != 2:
        sys.exit(__doc__)
    ref, out = args
    host, name, want = parse(ref)
    reg = Registry(host, name)
    with reg.get("manifests/" + want, ACCEPT) as r:
        manifest = json.load(r)
    if "manifests" in manifest:                  # an index: the linux/amd64 one
        for entry in manifest["manifests"]:
            p = entry.get("platform", {})
            if p.get("os") == "linux" and p.get("architecture") == "amd64":
                with reg.get("manifests/" + entry["digest"], ACCEPT) as r:
                    manifest = json.load(r)
                break
        else:
            sys.exit(f"{ref}: no linux/amd64 image in it")
    work = tempfile.mkdtemp(prefix="caiman-w0-", dir=os.path.dirname(os.path.abspath(out)))
    try:
        root = os.path.join(work, "root")
        os.mkdir(root)
        os.chmod(root, 0o755)
        cfg_file = os.path.join(work, "config")
        reg.blob(manifest["config"]["digest"], cfg_file)
        with open(cfg_file) as f:
            image = json.load(f)
        pulled = left_out = 0
        for n, layer in enumerate(manifest["layers"]):
            file = os.path.join(work, f"layer-{n}")
            pulled += reg.blob(layer["digest"], file)
            left_out += lay(root, file)
            os.unlink(file)
        c = image.get("config", {})
        for d in ("proc", "sys", "dev", "tmp", "run", "etc", ".caiman"):
            os.makedirs(os.path.join(root, d), exist_ok=True)
        os.chmod(os.path.join(root, "tmp"), 0o1777)
        with open(os.path.join(root, ".caiman", "config.json"), "w") as f:
            json.dump({
                "image": ref,
                "args": (c.get("Entrypoint") or []) + (c.get("Cmd") or []),
                "env": c.get("Env") or [],
                "workdir": c.get("WorkingDir") or "/",
                "user": c.get("User") or "",
                "stop_signal": c.get("StopSignal") or "",
            }, f)
        used = int(subprocess.run(["du", "-sm", root], check=True, capture_output=True, text=True).stdout.split()[0])
        size = used + used // 4 + slack
        if os.path.exists(out):
            os.unlink(out)
        subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-L", "worker", "-d", root, out, f"{size}M"], check=True)
        print(f"image={ref} layers={len(manifest['layers'])} pulled_mib={pulled >> 20} "
              f"files_mib={used} disk_mib={size} devices_left_out={left_out} "
              f"args={json.dumps((c.get('Entrypoint') or []) + (c.get('Cmd') or []))}")
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
