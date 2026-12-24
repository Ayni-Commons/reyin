#!/bin/bash
# Checks a BUILT Android APK against the app's security and packaging rules, reading the merged
# manifest and the resources out of the APK itself (a source file can say one thing and the
# merged result another: a library may add an exported receiver or a backup rule).
#
#   packaging/android/check-apk.sh path/to/app.apk
#   packaging/android/check-apk.sh --self-test     one failing case per rule, on small fixtures
#
# Needs aapt2 (ANDROID_HOME build-tools) and python3. Exit 0 = every rule holds.
set -euo pipefail

if [[ "${1:-}" == "" ]]; then
  echo "usage: $0 <apk> | --self-test" >&2
  exit 2
fi

# The newest build-tools that ship aapt2, unless AAPT2 names one.
if [[ -z "${AAPT2:-}" ]]; then
  sdk="${ANDROID_HOME:-/opt/homebrew/share/android-commandlinetools}"
  AAPT2="$(ls -d "$sdk"/build-tools/*/ | sort -V | tail -1)aapt2"
fi
export AAPT2

# The checks are Python, below the marker: bash 3.2 cannot hold them in a here-document.
exec python3 -I -c "$(sed '1,/^#PYTHON$/d' "$0")" "$@"
#PYTHON
import os, re, struct, subprocess, sys, tempfile, zipfile
import xml.etree.ElementTree as ET

APP_ID = "net.reyin.dev.editor"
LAUNCHER = "dev.dioxus.main.MainActivity"
MIN_SDK, TARGET_SDK = "31", "35"
# AndroidX adds this permission for itself, derived from the app id (its published manifest).
# Bluetooth printers need the two Bluetooth permissions of API 31 and later; the scan one must say
# it is never used for location, so no location permission is needed or asked.
SCAN = "android.permission.BLUETOOTH_SCAN"
PERMISSIONS = {"android.permission.INTERNET", APP_ID + ".DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION",
               SCAN, "android.permission.BLUETOOTH_CONNECT"}
# The value of `neverForLocation` in `android:usesPermissionFlags` (the SDK's attrs_manifest.xml), as the
# built APK stores it.
NEVER_FOR_LOCATION = 0x10000
# What the activity must handle itself: a restart would end the whole process (the framework exits
# when the activity is destroyed). Names as in ActivityInfo.CONFIG_*.
CONFIG_BITS = {
    "mcc": 0x1, "mnc": 0x2, "locale": 0x4, "touchscreen": 0x8, "keyboard": 0x10,
    "keyboardHidden": 0x20, "navigation": 0x40, "orientation": 0x80, "screenLayout": 0x100,
    "uiMode": 0x200, "screenSize": 0x400, "smallestScreenSize": 0x800, "density": 0x1000,
    "layoutDirection": 0x2000, "colorMode": 0x4000, "grammaticalGender": 0x8000,
    "fontWeightAdjustment": 0x10000000, "fontScale": 0x40000000,
}
ALL_DOMAINS = {"root", "file", "database", "sharedpref", "external",
               "device_root", "device_file", "device_database", "device_sharedpref"}
COMPONENTS = ("activity", "activity-alias", "service", "receiver", "provider")


class Node:
    """An XML element with its attributes by local name (no namespace)."""

    def __init__(self, tag, attrs=None, text=""):
        self.tag, self.attrs, self.text, self.kids = tag, attrs or {}, text, []

    def all(self, tag):
        found = [self] if self.tag == tag else []
        for kid in self.kids:
            found += kid.all(tag)
        return found

    def get(self, tag):
        return [kid for kid in self.kids if kid.tag == tag]


def from_xml(text):
    def conv(el):
        tag = el.tag.rsplit("}", 1)[-1]
        node = Node(tag, {k.rsplit("}", 1)[-1]: v for k, v in el.attrib.items()}, (el.text or "").strip())
        node.kids = [conv(kid) for kid in el]
        return node
    return conv(ET.fromstring(text))


def from_xmltree(text):
    """Reads `aapt2 dump xmltree`: nesting by indent, `A:` attributes, `T:` text."""
    root, stack = None, []
    for line in text.splitlines():
        m = re.match(r"( *)([NEAT]): ?(.*)", line)
        if not m or m.group(2) == "N":
            continue
        indent, kind, rest = len(m.group(1)), m.group(2), m.group(3)
        if kind == "E":
            node = Node(rest.split(" (line=")[0])
            while stack and stack[-1][0] >= indent:
                stack.pop()
            if stack:
                stack[-1][1].kids.append(node)
            else:
                root = node
            stack.append((indent, node))
        elif kind == "A":
            name, _, value = rest.partition("=")
            name = re.sub(r"\(0x[0-9a-f]+\)$", "", name).rsplit(":", 1)[-1]
            raw = re.search(r' \(Raw: "(.*)"\)$', value)
            if raw:
                value = raw.group(1)
            elif value.startswith('"') and value.endswith('"'):
                value = value[1:-1]
            stack[-1][1].attrs[name] = value
        else:
            stack[-1][1].text = rest.strip("'")
    return root


def flag(node, name):
    return node.attrs.get(name)


def check_manifest(m, res, resolve):
    """m: manifest Node; res(path) -> Node or None; resolve(ref) -> res path or None."""
    bad = []
    if m.attrs.get("package") != APP_ID:
        bad.append("application id is not " + APP_ID)
    sdk = (m.get("uses-sdk") or [Node("uses-sdk")])[0]
    for name, want in (("minSdkVersion", MIN_SDK), ("targetSdkVersion", TARGET_SDK)):
        if sdk.attrs.get(name) != want:
            bad.append(f"{name} is {sdk.attrs.get(name)}, not {want}")
    if m.attrs.get("compileSdkVersion") != TARGET_SDK:
        bad.append("compileSdkVersion is not " + TARGET_SDK)
    # `uses-permission-sdk-23` grants the same permission from API 23 on (every supported device).
    perms = {p.attrs.get("name") for tag in ("uses-permission", "uses-permission-sdk-23") for p in m.get(tag)}
    if perms != PERMISSIONS:
        bad.append(f"permissions differ from the exact list: {sorted(perms ^ PERMISSIONS)}")
    scans = [p for p in m.get("uses-permission") + m.get("uses-permission-sdk-23") if p.attrs.get("name") == SCAN]
    if scans and not all(never_for_location(p.attrs.get("usesPermissionFlags")) for p in scans):
        bad.append("BLUETOOTH_SCAN is not marked neverForLocation (Android would then treat a scan as location)")
    app = (m.get("application") or [Node("application")])[0]

    # Exported components: only the launcher. Without `exported`, a component with an intent filter
    # is exported (and a component without one is not, for providers since API 17).
    exported = set()
    for tag in COMPONENTS:
        for c in app.all(tag):
            ex = c.attrs.get("exported")
            if ex == "true" or (ex is None and c.get("intent-filter")):
                exported.add(c.attrs.get("name"))
    if exported != {LAUNCHER}:
        bad.append(f"exported components are {sorted(exported)}, not just the launcher")

    # Every intent filter in the manifest: only the launcher's single MAIN + LAUNCHER filter.
    for tag in COMPONENTS:
        for c in app.all(tag):
            for f in c.get("intent-filter"):
                acts = {a.attrs.get("name") for a in f.get("action")}
                cats = {a.attrs.get("name") for a in f.get("category")}
                ok = (c.attrs.get("name") == LAUNCHER and acts == {"android.intent.action.MAIN"}
                      and cats == {"android.intent.category.LAUNCHER"} and not f.get("data"))
                if not ok:
                    bad.append(f"extra intent filter on {c.attrs.get('name')} (actions {sorted(acts)})")
    launcher = [a for a in app.all("activity") if a.attrs.get("name") == LAUNCHER]
    if not launcher:
        bad.append("launcher activity is missing")
    else:
        act = launcher[0]
        if act.attrs.get("taskAffinity") != "":
            bad.append("launcher taskAffinity is not the empty string")
        if act.attrs.get("launchMode") not in ("singleTask", "2"):
            bad.append("launcher launchMode is not singleTask")
        cc = act.attrs.get("configChanges", "0")
        mask = int(cc, 16) if cc.startswith("0x") else 0
        if not cc.startswith("0x"):
            mask = sum(CONFIG_BITS.get(n, 0) for n in cc.split("|"))
        missing = [n for n, bit in CONFIG_BITS.items() if not mask & bit]
        if missing:
            bad.append(f"configChanges lacks {missing}: that change would restart (end) the app")

    if app.attrs.get("allowBackup") != "false":
        bad.append("allowBackup is not false")
    if "usesCleartextTraffic" in app.attrs:
        bad.append("usesCleartextTraffic is set")
    bad += check_extraction_rules(app.attrs.get("dataExtractionRules"), res, resolve)
    bad += check_network_config(app.attrs.get("networkSecurityConfig"), res, resolve)
    return bad


def never_for_location(value):
    """The usesPermissionFlags value: a name in a source file, a number in the built APK."""
    if not value:
        return False
    if "neverForLocation" in value.split("|"):
        return True
    number = re.search(r"(0x[0-9a-fA-F]+|\d+)$", value)
    return bool(number) and int(number.group(1), 0) & NEVER_FOR_LOCATION != 0


def load(ref, res, resolve):
    path = resolve(ref) if ref else None
    return res(path) if path else None


def check_extraction_rules(ref, res, resolve):
    root = load(ref, res, resolve)
    if root is None:
        return ["dataExtractionRules names no file"]
    bad = []
    for section in ("cloud-backup", "device-transfer"):
        parts = root.get(section)
        if len(parts) != 1:
            bad.append(f"data extraction rules have no single {section} section")
            continue
        if parts[0].get("include"):
            bad.append(f"data extraction rules include a domain in {section}")
        excluded = {e.attrs.get("domain") for e in parts[0].get("exclude") if e.attrs.get("path") in (".", "")}
        if excluded != ALL_DOMAINS:
            bad.append(f"{section} does not exclude every domain (missing {sorted(ALL_DOMAINS - excluded)})")
    return bad


def check_network_config(ref, res, resolve):
    root = load(ref, res, resolve)
    if root is None:
        return ["networkSecurityConfig names no file"]
    bad = []
    base = root.get("base-config")
    if len(base) != 1 or base[0].attrs.get("cleartextTrafficPermitted") != "false":
        bad.append("the network config base-config does not deny cleartext")
    others = [k.tag for k in root.kids if k.tag not in ("base-config", "domain-config")]
    if others:
        bad.append(f"the network config has unexpected elements {others}")
    configs = root.get("domain-config")
    permitted = [c for c in configs if c.attrs.get("cleartextTrafficPermitted") == "true"]
    if len(permitted) != 1 or len(configs) != 1:
        bad.append("the network config must have exactly one domain-config, the 127.0.0.1 one")
    for c in configs:
        domains = c.get("domain")
        if [d.text for d in domains] != ["127.0.0.1"] or domains[0].attrs.get("includeSubdomains") == "true":
            bad.append("cleartext is permitted for something other than 127.0.0.1 alone")
        if any(k.tag != "domain" for k in c.kids):
            bad.append("the 127.0.0.1 domain-config holds more than its domain")
    return bad


def elf_load_aligns(blob):
    """p_align of every PT_LOAD of a 64-bit little-endian ELF."""
    if blob[:4] != b"\x7fELF" or blob[4] != 2 or blob[5] != 1:
        return None
    phoff, = struct.unpack_from("<Q", blob, 0x20)
    phentsize, phnum = struct.unpack_from("<HH", blob, 0x36)
    aligns = []
    for i in range(phnum):
        off = phoff + i * phentsize
        ptype, = struct.unpack_from("<I", blob, off)
        if ptype == 1:
            aligns.append(struct.unpack_from("<Q", blob, off + 48)[0])
    return aligns


def check_library(blob):
    """libmain.so, as a byte string."""
    bad = []
    # The framework's developer-server client sends this query field; the bare `/_dioxus` stays
    # (a harmless endpoint string), so it is not tested. Behaviour is proved by a log, not here.
    if b"aslr_reference=" in blob:
        bad.append("libmain.so holds aslr_reference= (the developer-server client is linked)")
    aligns = elf_load_aligns(blob)
    if aligns is None:
        bad.append("libmain.so is not a 64-bit little-endian ELF")
    elif not aligns or min(aligns) < 1 << 14:
        # The zip alignment check says nothing here: the library is stored compressed.
        bad.append(f"libmain.so load alignment is {min(aligns) if aligns else 0}, under 16 KiB")
    return bad


def check_icon_background(node):
    """The icon's background file as a Node (None when the icon has no such drawable file).
    A `<color>` element in a drawable file reads its colour from an attribute and is black without
    one, so a colour given as text there paints a black icon: the colour belongs in a colour
    resource."""
    if node is not None and node.tag == "color":
        return ["the icon background is a drawable file with a <color> root (it draws black)"]
    return []


def run_aapt(*args):
    return subprocess.run([os.environ["AAPT2"], *args], check=True, capture_output=True, text=True).stdout


def check_apk(apk):
    def tree(path):
        try:
            return from_xmltree(run_aapt("dump", "xmltree", "--file", path, apk))
        except subprocess.CalledProcessError:
            return None
    resources = run_aapt("dump", "resources", apk)

    def resolve(ref):
        m = re.fullmatch(r"@(0x[0-9a-f]+)", ref or "")
        if not m:
            return None
        found = re.search(r"resource " + m.group(1) + r" [^\n]*\n\s+\(\) \(file\) (\S+)", resources)
        return found.group(1) if found else None

    manifest = tree("AndroidManifest.xml")
    if manifest is None:
        return ["no AndroidManifest.xml"]
    bad = check_manifest(manifest, tree, resolve)
    if re.search(r"resource 0x\w+ drawable/ic_launcher_background", resources):
        bad += check_icon_background(tree("res/drawable/ic_launcher_background.xml"))
    with zipfile.ZipFile(apk) as z:
        libs = [n for n in z.namelist() if n.startswith("lib/") and n.endswith(".so")]
        abis = {n.split("/")[1] for n in libs}
        if abis != {"arm64-v8a"}:
            bad.append(f"native libraries for {sorted(abis)}, not arm64-v8a alone")
        if "lib/arm64-v8a/libmain.so" in libs:
            bad += check_library(z.read("lib/arm64-v8a/libmain.so"))
        else:
            bad.append("no libmain.so")
    return bad


# ---- self-test: the good fixtures pass, and each rule has one failing case ------------------

def good_manifest(**change):
    xml = f"""<manifest package="{APP_ID}" compileSdkVersion="35">
  <uses-sdk minSdkVersion="31" targetSdkVersion="35"/>
  <uses-permission name="android.permission.INTERNET"/>
  <uses-permission name="{APP_ID}.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION"/>
  <uses-permission name="android.permission.BLUETOOTH_SCAN" usesPermissionFlags="neverForLocation"/>
  <uses-permission name="android.permission.BLUETOOTH_CONNECT"/>
  <application allowBackup="false" dataExtractionRules="@rules" networkSecurityConfig="@net">
    <activity name="{LAUNCHER}" exported="true" taskAffinity="" launchMode="singleTask"
        configChanges="{change.get('cc', '|'.join(CONFIG_BITS))}">
      <intent-filter><action name="android.intent.action.MAIN"/><category name="android.intent.category.LAUNCHER"/></intent-filter>
    </activity>
    <provider name="androidx.startup.InitializationProvider" exported="false"/>
    {change.get('extra', '')}
  </application>
</manifest>"""
    for old, new in change.get("swap", []):
        assert old in xml, old
        xml = xml.replace(old, new)
    return from_xml(xml)


def rules(**change):
    excludes = "".join(f'<exclude domain="{d}" path="."/>' for d in sorted(ALL_DOMAINS))
    inc = change.get("include", "")
    return f"<data-extraction-rules><cloud-backup>{excludes}{inc}</cloud-backup><device-transfer>{excludes}</device-transfer></data-extraction-rules>"


def without(name):
    """The full configChanges list minus one name."""
    return "|".join(n for n in CONFIG_BITS if n != name)


def net(base='<base-config cleartextTrafficPermitted="false"/>',
        dom='<domain-config cleartextTrafficPermitted="true"><domain>127.0.0.1</domain></domain-config>'):
    return f"<network-security-config>{base}{dom}</network-security-config>"


def files(rules_xml=None, net_xml=None):
    table = {"rules": from_xml(rules_xml or rules()), "net": from_xml(net_xml or net())}
    return (lambda p: table.get(p)), (lambda ref: ref[1:] if ref in ("@rules", "@net") else None)


def self_test():
    failures = []

    def expect(label, problems, needle=None):
        hit = bool(problems) if needle is None else any(needle in p for p in problems)
        if needle is None and problems:
            print(f"FAIL {label}: expected a pass, got {problems}")
            failures.append(label)
        elif needle is not None and not hit:
            print(f"FAIL {label}: expected a problem with '{needle}', got {problems}")
            failures.append(label)
        else:
            print(f"ok   {label}")

    res, resolve = files()
    expect("good manifest passes", check_manifest(good_manifest(), res, resolve))
    cases = [
        ("exported receiver", good_manifest(extra='<receiver name="androidx.profileinstaller.ProfileInstallReceiver" exported="true"/>'), None, "exported components"),
        ("receiver exported by its filter", good_manifest(extra='<receiver name="r"><intent-filter><action name="x"/></intent-filter></receiver>'), None, "exported components"),
        ("a link filter on the launcher", good_manifest(swap=[('<category name="android.intent.category.LAUNCHER"/>', '<category name="android.intent.category.LAUNCHER"/><data scheme="https"/>')]), None, "extra intent filter"),
        ("usesCleartextTraffic", good_manifest(swap=[('allowBackup="false"', 'allowBackup="false" usesCleartextTraffic="true"')]), None, "usesCleartextTraffic"),
        ("backup on", good_manifest(swap=[('allowBackup="false"', 'allowBackup="true"')]), None, "allowBackup"),
        ("missing taskAffinity", good_manifest(swap=[(' taskAffinity=""', "")]), None, "taskAffinity"),
        ("standard launch mode", good_manifest(swap=[('launchMode="singleTask"', 'launchMode="0"')]), None, "launchMode"),
        ("missing uiMode in configChanges", good_manifest(cc=without("uiMode")), None, "uiMode"),
        ("missing fontWeightAdjustment in configChanges", good_manifest(cc=without("fontWeightAdjustment")), None, "fontWeightAdjustment"),
        ("missing keyboard in configChanges", good_manifest(cc=without("keyboard")), None, "keyboard"),
        ("an extra permission", good_manifest(swap=[('<application', '<uses-permission name="android.permission.ACCESS_FINE_LOCATION"/><application')]), None, "permissions"),
        ("Bluetooth scan without neverForLocation", good_manifest(swap=[(' usesPermissionFlags="neverForLocation"', "")]), None, "neverForLocation"),
        ("Bluetooth scan flags as aapt2 prints them", good_manifest(swap=[('usesPermissionFlags="neverForLocation"', 'usesPermissionFlags="0x10000"')]), "pass", None),
        ("an old Bluetooth permission", good_manifest(swap=[('<application', '<uses-permission name="android.permission.BLUETOOTH"/><application')]), None, "permissions"),
        ("an extra permission for API 23 and up", good_manifest(swap=[('<application', '<uses-permission-sdk-23 name="android.permission.CAMERA"/><application')]), None, "permissions"),
        ("wrong target SDK", good_manifest(swap=[('targetSdkVersion="35"', 'targetSdkVersion="34"')]), None, "targetSdkVersion"),
        ("rules that include a domain", good_manifest(), dict(rules_xml=rules(include='<include domain="file" path="."/>')), "include a domain"),
        ("rules missing a domain", good_manifest(), dict(rules_xml=rules().replace('<exclude domain="root" path="."/>', "", 1)), "does not exclude"),
        ("a second cleartext domain", good_manifest(), dict(net_xml=net(dom='<domain-config cleartextTrafficPermitted="true"><domain>127.0.0.1</domain><domain>10.0.2.2</domain></domain-config>')), "other than 127.0.0.1"),
        ("subdomains of 127.0.0.1", good_manifest(), dict(net_xml=net(dom='<domain-config cleartextTrafficPermitted="true"><domain includeSubdomains="true">127.0.0.1</domain></domain-config>')), "other than 127.0.0.1"),
        ("a permissive base-config", good_manifest(), dict(net_xml=net(base='<base-config cleartextTrafficPermitted="true"/>')), "base-config"),
        ("a missing network config file", good_manifest(), "nonet", "networkSecurityConfig"),
    ]
    for label, manifest, extra, needle in cases:
        if extra == "pass":
            expect(label, check_manifest(manifest, res, resolve))
            continue
        if extra == "nonet":
            r, rs = (lambda p: None), (lambda ref: ref[1:])
        elif extra:
            r, rs = files(**extra)
        else:
            r, rs = res, resolve
        expect(label, check_manifest(manifest, r, rs), needle)

    expect("an icon background colour resource passes", check_icon_background(None))
    expect("an icon background drawable with a color root", check_icon_background(Node("color", text="#F6F4ED")), "draws black")

    elf = bytearray(64 + 56)
    elf[:6] = b"\x7fELF\x02\x01"
    struct.pack_into("<Q", elf, 0x20, 64)
    struct.pack_into("<HH", elf, 0x36, 56, 1)
    struct.pack_into("<I", elf, 64, 1)
    struct.pack_into("<Q", elf, 64 + 48, 1 << 14)
    expect("good library passes", check_library(bytes(elf)))
    expect("a library holding aslr_reference=", check_library(bytes(elf) + b"/_dioxus?aslr_reference=%d"), "aslr_reference=")
    expect("a bare /_dioxus is allowed", check_library(bytes(elf) + b"ws://{}/_dioxus"))
    struct.pack_into("<Q", elf, 64 + 48, 1 << 12)
    expect("a library with 4 KiB alignment", check_library(bytes(elf)), "load alignment")
    return 1 if failures else 0


if sys.argv[1] == "--self-test":
    sys.exit(self_test())
problems = check_apk(sys.argv[1])
for p in problems:
    print("FAIL " + p)
print(("check-apk: %d problem(s)" % len(problems)) if problems else "check-apk: every rule holds")
sys.exit(1 if problems else 0)
