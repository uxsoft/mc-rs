"""Fixed SSH VFS protocol. Paths/data arrive on stdin, never in shell commands."""
import errno
import json
import os
import stat
import sys
import tempfile
import threading

inp, out = sys.stdin.buffer, sys.stdout.buffer


def reply(value):
    out.write(json.dumps(value, ensure_ascii=True).encode() + b"\n")
    out.flush()


def request():
    line = inp.readline(1024 * 1024)
    if not line:
        raise EOFError()
    return json.loads(line)


def metadata(path, follow=False):
    s = os.stat(path, follow_symlinks=follow)
    kind = "directory" if stat.S_ISDIR(s.st_mode) else "file" if stat.S_ISREG(s.st_mode) else "symlink" if stat.S_ISLNK(s.st_mode) else "special"
    return dict(kind=kind, size=s.st_size, modified=max(0, int(s.st_mtime)), mode=stat.S_IMODE(s.st_mode))


def sync(fd):
    """Flush to disk, reporting in so that the client does not time out."""
    errors = []

    def run():
        try:
            os.fsync(fd)
        except OSError as e:
            errors.append(e)

    thread = threading.Thread(target=run, daemon=True)
    thread.start()
    while thread.is_alive():
        thread.join(3)
        if thread.is_alive():
            reply(dict(wait=True))
    if errors:
        raise errors[0]


def handle(r):
    op, path = r["op"], r["path"]
    if op == "ping":
        reply(None)
    elif op == "metadata":
        reply(metadata(path, r["follow"]))
    elif op == "list_stream":
        with os.scandir(path) as listing:
            for i, entry in enumerate(listing):
                if i >= 100000:
                    raise ValueError("Remote directory exceeds 100,000 entries")
                try:
                    info = metadata(entry.path)
                except FileNotFoundError:
                    continue  # Deleted since it was listed.
                reply(dict(name=entry.name, **info))
        reply(None)
    elif op == "canonical":
        reply(os.path.realpath(path))
    elif op == "readlink":
        reply(os.readlink(path))
    elif op == "set_metadata":
        os.utime(path, (r["modified"], r["modified"]), follow_symlinks=False)
        if r.get("mode") is not None:
            os.chmod(path, r["mode"] & 0o777)
        reply(None)
    elif op == "mkdir":
        os.mkdir(path)
        reply(None)
    elif op == "rename":
        # An explicit rename must never turn into copy/delete after a lost reply.
        # Refuse platforms without an atomic no-replace rename primitive.
        import ctypes
        libc = ctypes.CDLL(None, use_errno=True)
        source, target = os.fsencode(path), os.fsencode(r["to"])
        if sys.platform.startswith("linux") and hasattr(libc, "renameat2"):
            rename = libc.renameat2
            rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
            rename.restype = ctypes.c_int
            result = rename(-100, source, -100, target, 1)  # AT_FDCWD, RENAME_NOREPLACE
        elif sys.platform == "darwin" and hasattr(libc, "renamex_np"):
            rename = libc.renamex_np
            rename.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
            rename.restype = ctypes.c_int
            result = rename(source, target, 4)  # RENAME_EXCL
        else:
            raise ValueError("Atomic no-replace rename is unavailable on this SSH server")
        if result != 0:
            code = ctypes.get_errno()
            raise OSError(code, os.strerror(code))
        reply(None)
    elif op == "remove":
        (os.rmdir if r["directory"] else os.unlink)(path)
        reply(None)
    elif op == "read":
        with os.fdopen(os.open(path, os.O_RDONLY | os.O_NONBLOCK), "rb", buffering=0) as f:
            if not stat.S_ISREG(os.fstat(f.fileno()).st_mode):
                raise ValueError("Only regular files may be read")
            reply(None)
            while True:
                r = request()
                if "seek" in r:
                    reply(f.seek(*r["seek"]))
                else:
                    data = f.read(min(65536, max(0, r["read"])))
                    reply(len(data))
                    out.write(data)
                    out.flush()
    elif op == "write":
        fd, stage = tempfile.mkstemp(prefix=".mc-upload-", dir=os.path.dirname(path))
        try:
            with os.fdopen(fd, "wb") as f:
                reply(stage)
                while True:
                    chunk = request()
                    if "commit" in chunk:
                        f.flush()
                        if os.fstat(f.fileno()).st_size != chunk["size"]:
                            raise ValueError("Incomplete SSH upload; destination was not published")
                        sync(f.fileno())
                        break
                    length = chunk["write"]
                    if not 0 <= length <= 65536:
                        raise ValueError("Invalid write length")
                    data = inp.read(length)
                    if len(data) != length:
                        raise EOFError()
                    f.write(data)
                    reply(None)
            if chunk.get("modified") is not None:
                os.utime(stage, (chunk["modified"], chunk["modified"]))
            mode = chunk.get("mode")
            if mode is None:  # mkstemp made a private file.
                umask = os.umask(0o077)
                os.umask(umask)
                mode = 0o666 & ~umask
            os.chmod(stage, mode & 0o777)
            if r["overwrite"]:
                os.replace(stage, path)
            else:
                # Atomic no-replace publication, including concurrent creators.
                os.link(stage, path)
                os.unlink(stage)
            reply(None)
        finally:
            if os.path.exists(stage):
                os.unlink(stage)
    else:
        raise ValueError("Unsupported SSH filesystem operation")


def main():
    # Short operations share one process. An open file keeps its own until the end, because
    # a failure would leave the client's remaining data unread.
    while True:
        r = request()
        try:
            handle(r)
        except EOFError:
            raise
        except Exception as error:
            reply(dict(error=str(error), missing=isinstance(error, OSError) and error.errno == errno.ENOENT))
        if r.get("op") in ("read", "write"):
            return


try:
    main()
except (EOFError, BrokenPipeError):
    pass
