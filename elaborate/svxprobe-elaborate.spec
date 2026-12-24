# PyInstaller recipe: the harness, Python and pyslang in one folder that runs without
# an installed Python (#277). From elaborate/:
#
#   uv run --group freeze pyinstaller --noconfirm svxprobe-elaborate.spec
#
# writes dist/svxprobe-elaborate/. It is a folder and not one file on purpose: a
# one-file build unpacks itself into the temp folder at every start, and does not run
# at all where that folder is mounted `noexec` (ADR 0009).

import sysconfig
from pathlib import Path

from PyInstaller.utils.hooks import copy_metadata

# The licences of what goes along ask for their text to go along too.
python_license = next(
    p
    for d in (sysconfig.get_path("stdlib"), sysconfig.get_config_var("installed_base"))
    if (p := Path(d) / "LICENSE.txt").is_file()
)
licenses = [(str(python_license), "licenses/python"), *copy_metadata("pyslang")]

a = Analysis(["svxprobe_elaborate/elaborate.py"], datas=licenses)
exe = EXE(PYZ(a.pure), a.scripts, exclude_binaries=True, name="svxprobe-elaborate")
COLLECT(exe, a.binaries, a.datas, name="svxprobe-elaborate")
