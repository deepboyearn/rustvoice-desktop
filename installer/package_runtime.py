"""Package the relocatable Windows speech runtime as a separate release asset."""

import shutil
import sys
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

python, crt, packages, output = map(Path, sys.argv[1:])
base = Path(".cache/python/cpython-runtime")
entries = {base / "python.exe": python / "python.exe", base / "LICENSE.txt": python / "LICENSE.txt"}
entries.update((base / dll.name, dll) for dll in sorted(crt.glob("*.dll")))
entries.update((base / dll.name, dll) for dll in sorted(python.glob("*.dll")))


def add_tree(source, target, excluded):
    for path in sorted(source.rglob("*")):
        relative = path.relative_to(source)
        if path.is_file() and not set(relative.parts) & excluded and path.suffix != ".pyc":
            entries[target / relative] = path


add_tree(python / "DLLs", base / "DLLs", {"__pycache__"})
add_tree(python / "Lib", base / "Lib", {"__pycache__", "site-packages", "test"})
add_tree(packages, Path(".venv/Lib/site-packages"), {"__pycache__", ".lock"})
output.parent.mkdir(parents=True, exist_ok=True)
with ZipFile(output, "w", compression=ZIP_DEFLATED, compresslevel=1) as archive:
    for target, source in sorted(entries.items()):
        info = ZipInfo(target.as_posix())
        info.compress_type = ZIP_DEFLATED
        info.compress_level = 1
        with source.open("rb") as stream, archive.open(info, "w", force_zip64=True) as item:
            shutil.copyfileobj(stream, item, 1024 * 1024)
