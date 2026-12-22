"""Black-box checks through the installed build's accessibility tree."""
import os
from pathlib import Path
import re
import subprocess as sp
import time
import pyatspi
from inputs import LOCALES
from locale_tests import effective as system_locale

ref = os.environ["ref"]
app = os.environ["app"]
base = ["flatpak", "run", "--user", "--unshare=network", "--nofilesystem=host",
        "--nofilesystem=home", "--no-talk-name=org.freedesktop.Flatpak"]


def message(lang, key):
    text = (LOCALES / lang / "main.ftl").read_text()
    return re.search("^" + key + " = (.+)$", text, re.M)[1]


def wait_for(name):
    end = time.monotonic() + 20
    while time.monotonic() < end:
        stack = [pyatspi.Registry.getDesktop(0)]
        while stack:
            node = stack.pop()
            if node.name == name:
                return node
            stack.extend(child for child in node if child)
        time.sleep(0.1)
    raise RuntimeError("installed UI did not expose required accessible control")


def activate(label):
    action = wait_for(label).queryAction()
    assert action.doAction(0)


def launch(locale, effective, choose=None):
    cmd = base + ["--env=LANG=" + locale, "--env=GTK_A11Y=atspi"]
    help_text = sp.check_output(cmd + ["--command=revolution-drive", ref, "--help"], text=True, timeout=30)
    assert message(effective, "cli-about") in help_text
    gui = sp.Popen(cmd + [ref], stdout=sp.DEVNULL, stderr=sp.DEVNULL)
    try:
        wait_for(message(effective, "gui-oauth-setup-title"))
        if choose:
            activate(message(effective, "gui-language-label"))
            activate(choose)
            activate(message(effective, "gui-apply"))
        assert gui.poll() is None
        profile = Path.home()/".var/app"/app
        assert not any(profile.rglob("accounts.toml"))
        assert not any(profile.rglob("credentials"))
    finally:
        gui.terminate()
        gui.wait(timeout=10)


for system, effective in [("pl_PL.UTF-8","pl"), ("en_US.UTF-8","en-US"), ("zz_ZZ.UTF-8","en-US")]:
    launch(system, system_locale(system,effective))
for tag in sorted(p.name for p in LOCALES.iterdir() if p.is_dir()):
    launch("en_US.UTF-8","en-US",message(tag,"gui-language-name"))
    launch("en_US.UTF-8",tag,message(tag,"gui-language-system"))
    launch("pl_PL.UTF-8",system_locale("pl_PL.UTF-8","pl"))
