"""Generate the desktop metadata from the production Fluent catalog directories."""
from configparser import ConfigParser
from pathlib import Path
import re
import sys
from xml.sax.saxutils import escape

APP = "io.github.kasiol67.RevolutionDrive"


def effective(lang,default):
    tag=lang.split(".")[0].replace("_","-")
    base=tag.split("-")[0]
    tags=sorted(p.parent.name for p in Path("crates/i18n/locales").glob("*/main.ftl"))
    preferred=[tag,base]
    if default.split("-")[0]==base:
        preferred.append(default)
    preferred.extend(t for t in tags if t.startswith(base+"-"))
    return next((value for value in preferred if value in tags),"en-US")


def generate(destination, catalogs=Path("crates/i18n/locales")):
    destination.mkdir(exist_ok=True, parents=True)
    desktop = (Path("data")/(APP+".desktop")).read_text()
    xml = (Path("data")/(APP+".metainfo.xml")).read_text()
    comments, summaries, descriptions = [], [], []
    tags = sorted(p.name for p in catalogs.iterdir() if p.is_dir())
    tags.remove("en-US")
    for tag in ["en-US", *tags]:
        if not re.fullmatch(r"[a-zA-Z0-9-]+",tag):
            raise ValueError("invalid tag")
        locale = tag.replace("-", "_")
        suffix = "" if tag=="en-US" else f"[{locale}]"
        attribute = "" if tag=="en-US" else f' xml:lang="{locale}"'
        catalog = (catalogs/tag/"main.ftl").read_text()
        def message(name):
            match=re.search("^"+name+" = ([^{}\n]+)$",catalog,re.M)
            if not match:
                raise ValueError(f"{tag}: {name}")
            return match[1]
        summary=message("desktop-comment")
        comments.append(f"Comment{suffix}={summary}")
        summaries.append(f"  <summary{attribute}>{escape(summary)}</summary>")
        descriptions.append(f"    <p{attribute}>{escape(message('desktop-description'))}</p>")
    desktop=re.sub(r"(?m)(?:^Comment(?:\[.*?\])?=.*\n)+",lambda m:"\n".join(comments)+"\n",desktop)
    xml=re.sub(r"(?m)(?:^  <summary.*\n)+",lambda m:"\n".join(summaries)+"\n",xml)
    xml=re.sub(r"(?s)<description>.*?</description>",lambda m:"<description>\n"+"\n".join(descriptions)+"\n  </description>",xml)
    (destination/(APP+".desktop")).write_text(desktop)
    (destination/(APP+".metainfo.xml")).write_text(xml)


def permissions(path):
    metadata = ConfigParser(interpolation=None)
    metadata.optionxform=str
    metadata.read(path)
    context=metadata["Context"]
    if set(context.get("filesystems","").strip(";").split(";")) != {"~/RevolutionDrive:create"}:
        raise ValueError("unexpected filesystem scope")
    if context.get("sockets","").strip(";") and not set(context["sockets"].strip(";").split(";")) <= {"wayland","fallback-x11"}:
        raise ValueError("unexpected sockets")
    policy=dict(metadata["Session Bus Policy"])
    if policy != {"org.freedesktop.Flatpak":"talk","org.kde.StatusNotifierWatcher":"talk"}:
        raise ValueError("unexpected session bus permissions")


if __name__=="__main__":
    if sys.argv[1]=="verify-permissions":
        permissions(Path(sys.argv[2]))
    else:
        generate(Path(sys.argv[1]))
