"""Prepare a simulator runtime directory under a trusted parent and stage secrets."""

import os
from pathlib import Path
import re
import secrets
import stat
import sys

PMS_TOKEN_RE = re.compile(r'^#define[ \t]*PMS_TOKEN[ \t]*"([^"]*)"')


def _is_trusted_ancestor_stat(st):
    euid = os.geteuid()
    if not stat.S_ISDIR(st.st_mode):
        return False
    if st.st_uid not in (0, euid):
        return False
    mode = st.st_mode
    if mode & stat.S_ISVTX:
        return True
    if mode & stat.S_IWOTH:
        return False
    if mode & stat.S_IWGRP:
        return st.st_uid == euid and st.st_gid == os.getegid()
    return True


def _validate_existing_ancestors(path_str, symlinks_left=40):
    if not path_str or path_str == "/":
        raise OSError("refusing root or empty simulator runtime directory")
    if hasattr(os, "geteuid"):
        root_st = os.lstat("/")
        if not _is_trusted_ancestor_stat(root_st):
            raise OSError("untrusted root directory permissions or ownership")
    parts = [p for p in path_str.split("/") if p and p != "."]
    if ".." in parts:
        raise OSError(f"parent traversal is not allowed in runtime path: {path_str}")
    cur = Path("/")
    for idx, part in enumerate(parts):
        cur = cur / part
        is_last = idx == len(parts) - 1
        try:
            st = os.lstat(cur)
        except FileNotFoundError:
            return
        if stat.S_ISLNK(st.st_mode):
            if is_last:
                raise OSError(f"{cur} must not be a symlink")
            if hasattr(os, "geteuid") and st.st_uid not in (0, os.geteuid()):
                raise OSError(f"untrusted symlink in runtime parent path: {cur}")
            if symlinks_left <= 0:
                raise OSError(f"too many symlink levels resolving {cur}")
            target = os.readlink(cur)
            resolved = os.path.normpath(os.path.join(os.fspath(cur.parent), target))
            remaining = parts[idx + 1 :]
            next_path = os.path.join(resolved, *remaining) if remaining else resolved
            _validate_existing_ancestors(next_path, symlinks_left - 1)
            return
        if not stat.S_ISDIR(st.st_mode):
            raise OSError(f"{cur} must be a directory")
        if not is_last and hasattr(os, "geteuid") and not _is_trusted_ancestor_stat(st):
            raise OSError(f"untrusted ancestor directory permissions or ownership: {cur}")


def _open_prepared(runtime):
    raw = os.fspath(runtime)
    if not raw:
        raise OSError("empty simulator runtime path")
    while len(raw) > 1 and raw.endswith("/"):
        raw = raw[:-1]
    if not os.path.isabs(raw):
        raw = os.path.join(os.getcwd(), raw)

    _validate_existing_ancestors(raw)

    path = Path(raw)
    # Restrict new parent directories too. Do not change permissions on existing paths.
    old_umask = os.umask(0o077)
    try:
        path.mkdir(parents=True, exist_ok=True)
    finally:
        os.umask(old_umask)

    flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0)
    dirfd = os.open(path, flags)
    try:
        info = os.fstat(dirfd)
        if not stat.S_ISDIR(info.st_mode) or (
            hasattr(os, "geteuid")
            and (info.st_uid != os.geteuid() or info.st_mode & (stat.S_IWGRP | stat.S_IWOTH))
        ):
            raise OSError(
                f"{path} must be a directory you own, with no group or other write access"
            )
        if hasattr(os, "geteuid"):
            pfd = os.open("..", flags, dir_fd=dirfd)
            try:
                pinfo = os.fstat(pfd)
                if not _is_trusted_ancestor_stat(pinfo):
                    raise OSError(f"untrusted parent directory for {path}")
            finally:
                os.close(pfd)
        return dirfd
    except BaseException:
        os.close(dirfd)
        raise


def prepare(runtime):
    dirfd = _open_prepared(runtime)
    os.close(dirfd)


def _read_pms_token(config_path):
    try:
        text = Path(config_path).read_text(encoding="utf-8")
    except OSError:
        return ""
    for line in text.splitlines():
        match = PMS_TOKEN_RE.match(line)
        if match:
            return match.group(1)
    return ""


def stage_token(runtime, config_path):
    dirfd = _open_prepared(runtime)
    try:
        token = _read_pms_token(config_path)
        if not token:
            raise OSError(f"no PMS_TOKEN in {config_path}")

        target = "plxnative-token"
        try:
            existing = os.lstat(target, dir_fd=dirfd)
        except FileNotFoundError:
            existing = None
        if existing is not None and not stat.S_ISREG(existing.st_mode):
            raise OSError(f"{Path(runtime, target)} must be a regular file")

        tmp = f".plxnative-token.{os.getpid()}.{secrets.token_hex(6)}.tmp"
        tfd = os.open(
            tmp,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0),
            0o600,
            dir_fd=dirfd,
        )
        try:
            os.fchmod(tfd, 0o600)
            data = token.encode("utf-8")
            view = memoryview(data)
            while view:
                written = os.write(tfd, view)
                if written <= 0:
                    raise OSError("short write staging token")
                view = view[written:]
        except BaseException:
            os.close(tfd)
            try:
                os.unlink(tmp, dir_fd=dirfd)
            except OSError:
                pass
            raise
        os.close(tfd)
        try:
            os.replace(tmp, target, src_dir_fd=dirfd, dst_dir_fd=dirfd)
        except BaseException:
            try:
                os.unlink(tmp, dir_fd=dirfd)
            except OSError:
                pass
            raise
    finally:
        os.close(dirfd)


def main(argv=None):
    args = list(sys.argv[1:] if argv is None else argv)
    try:
        if len(args) == 1:
            prepare(args[0])
        elif len(args) == 3 and args[0] == "--stage-token":
            stage_token(args[1], args[2])
        else:
            sys.stderr.write(
                "usage: sim_runtime.py <runtime-dir> | --stage-token <runtime-dir> <config-header>\n"
            )
            return 2
    except OSError as exc:
        sys.stderr.write(f"simulator runtime: {exc}\n")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
