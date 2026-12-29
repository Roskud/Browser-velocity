#!/usr/bin/env python3
"""Prepares the files and the notes of a GitHub release from one CI build.

usage: prepare-release.py <version> <owner/repository> <commit> <run url> <dist dir> <out dir>

`dist dir` is the artifact of the `windows-release` job: the executable, the
installer and the reports of the end-to-end self-test that ran against them.
The release is made of exactly those files. Nothing is published that was not
tested: the script refuses (exit code 1) unless both self-test reports - of
the built executable and of the copy the installer installed - are there and
without a failed step.

Writes into `out dir`: the files to attach, `SHA256SUMS.txt` and, next to the
directory, `<out dir>.notes.md`. The notes carry the section of this version
from `CHANGELOG.md`, when there is one.
"""

import hashlib
import json
import pathlib
import re
import shutil
import sys
import zipfile
import zlib


def fail(message: str) -> None:
    print(f"::error::{message}")
    sys.exit(1)


def report(dist: pathlib.Path, name: str) -> dict:
    path = dist / name
    if path.is_symlink() or not path.is_file():
        fail(f"{name} is missing: this build was not put through the self-test")
    data = json.loads(path.read_text(encoding="utf-8-sig"))
    if data.get("suite") != "full":
        fail(f"{name}: expected the full self-test suite")
    if data.get("ok") is not True or data.get("failed") != 0 or not data.get("passed"):
        fail(
            f"{name}: the self-test did not pass "
            f"({data.get('passed')} passed, {data.get('failed')} failed)"
        )
    return data


def signing(dist: pathlib.Path) -> dict:
    """Whether the build was signed, as its CI job found it (`signing.json`).

    A build without the file (made before signing was set up) is unsigned.
    """
    path = dist / "signing.json"
    if not path.is_file():
        return {"signed": False, "publisher": ""}
    data = json.loads(path.read_text(encoding="utf-8-sig"))
    return {"signed": data.get("signed") is True, "publisher": str(data.get("publisher") or "")}


def signing_note(signed: dict) -> str:
    """What the notes say about the signature of the files."""
    if signed["signed"]:
        publisher = f" («{signed['publisher']}»)" if signed["publisher"] else ""
        return (
            f"- Файлы подписаны сертификатом подписи кода{publisher} с меткой времени: Windows "
            "показывает издателя, а подпись подтверждает, что файл не изменён после сборки. "
            "SmartScreen может некоторое время предупреждать о новой версии, пока у неё не "
            "накопится репутация («Подробнее» → «Выполнить в любом случае»)."
        )
    return (
        "- Файлы **не подписаны** сертификатом подписи кода, поэтому Windows SmartScreen "
        "предупредит о неизвестном издателе («Подробнее» → «Выполнить в любом случае»), а "
        "некоторые антивирусы могут относиться к ним настороженно. Убедиться, что файл тот "
        "самый, можно по контрольной сумме ниже."
    )


SAFE_PART = re.compile(r"^[A-Za-z0-9_-][A-Za-z0-9._-]*$")
MAX_DELTA_FILES = 512
MAX_DELTA_FILE_BYTES = 1024 * 1024 * 1024
MAX_DELTA_PATH_LEN = 200
OLD_SUFFIX = ".velocity-old"
VERSION_RE = re.compile(r"^\d+\.\d+\.\d+$")
WINDOWS_RESERVED = {
    "CON",
    "PRN",
    "AUX",
    "NUL",
    *(f"COM{i}" for i in range(1, 10)),
    *(f"LPT{i}" for i in range(1, 10)),
}


def sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def is_safe_delta_path(path: str) -> bool:
    if not path or len(path) > MAX_DELTA_PATH_LEN or path.startswith("/"):
        return False
    parts = path.split("/")
    if len(parts) > 3:
        return False
    for part in parts:
        if (
            not part
            or part in (".", "..")
            or not SAFE_PART.match(part)
            or part.endswith(".")
            or part.endswith(OLD_SUFFIX)
            or part.split(".", 1)[0].upper() in WINDOWS_RESERVED
        ):
            return False
    return True


def update_manifest(version: str, portable: pathlib.Path) -> dict | None:
    """The manifest of an update by changed files (`src/update/delta.rs`).

    Lists every file of the portable ZIP with its size and SHA-256; the
    browser fetches only the files that differ from its own, out of the ZIP,
    by their place in it. A ZIP the browser could not read that way - ZIP64,
    another packing than stored or deflate, a name it would refuse - gets no
    manifest: the update is then made with the installer, as before.
    """
    files = []
    seen_lower: set[str] = set()
    with zipfile.ZipFile(portable) as archive:
        for entry in archive.infolist():
            if entry.is_dir():
                continue
            is_symlink = ((entry.external_attr >> 16) & 0o170000) == 0o120000
            if (
                is_symlink
                or not is_safe_delta_path(entry.filename)
                or entry.filename.lower() in seen_lower
                or entry.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED)
                or (entry.compress_type == zipfile.ZIP_STORED and entry.compress_size != entry.file_size)
                or entry.flag_bits & 1
                or entry.file_size > MAX_DELTA_FILE_BYTES
                or max(entry.file_size, entry.compress_size, entry.header_offset) >= 0xFFFFFFFF
            ):
                print(f"::warning::no update manifest: {entry.filename} cannot be fetched on its own")
                return None
            seen_lower.add(entry.filename.lower())
            if len(files) >= MAX_DELTA_FILES:
                print(f"::warning::no update manifest: more than {MAX_DELTA_FILES} files in ZIP")
                return None
            digest = hashlib.sha256()
            with archive.open(entry) as stream:
                for chunk in iter(lambda: stream.read(1 << 20), b""):
                    digest.update(chunk)
            files.append({"path": entry.filename, "size": entry.file_size, "sha256": digest.hexdigest()})
    if portable.stat().st_size >= 0xFFFFFFFF or not any(f["path"] == "velocity.exe" for f in files):
        print("::warning::no update manifest: the ZIP is too large or lacks the browser")
        return None
    return {"version": version, "archive": portable.name, "files": files}


def changelog_section(text: str, version: str) -> str:
    """The body of the `## <version>` section of the changelog, or nothing."""
    lines, inside = [], False
    for line in text.splitlines():
        if line.startswith("## "):
            if inside:
                break
            inside = line[3:].strip() == version
        elif inside:
            lines.append(line)
    return "\n".join(lines).strip()


def unwrapped(text: str) -> str:
    """Joins the lines of wrapped paragraphs and list items.

    A release description, unlike a Markdown file, is shown with every line
    break kept, so text wrapped at 80 columns would be broken mid-sentence.
    """
    out: list[str] = []
    fenced = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("```"):
            fenced = not fenced
            out.append(line)
            continue
        begins = (
            not stripped
            or stripped.startswith(("#", "|", ">", "- ", "* ", "+ ", "<!--"))
            or re.match(r"\d+[.)] ", stripped) is not None
        )
        previous = out[-1].strip() if out else ""
        if fenced or begins or not previous or previous.startswith(("#", "|", "```")):
            out.append(line)
        else:
            out[-1] = f"{out[-1]} {stripped}"
    return "\n".join(out)


def main() -> None:
    if len(sys.argv) != 7:
        fail(__doc__.strip().splitlines()[2])
    version, repository, commit, run_url = sys.argv[1:5]
    if not VERSION_RE.match(version):
        fail(f"invalid release version: {version!r}")
    dist, out = pathlib.Path(sys.argv[5]), pathlib.Path(sys.argv[6])
    root = pathlib.Path(__file__).resolve().parent.parent

    built = report(dist, "selftest-report-default.json")
    installed = report(dist, "selftest-report-installed.json")
    if built.get("version") != version or installed.get("version") != version:
        fail(
            f"the reports are for version {built.get('version')} / {installed.get('version')}, "
            f"not for {version}"
        )

    built_engine = built.get("environment", {}).get("engine", "")
    installed_engine = installed.get("environment", {}).get("engine", "")
    if "CEF" not in built_engine or "CEF" not in installed_engine:
        fail("the reports did not run on Chromium/CEF")
    if built_engine != installed_engine:
        fail("the built and installed copies used different engines")
    matrix = pathlib.Path(__file__).resolve().parents[1] / "src/app/shell/web-compat-steps.txt"
    required = matrix.read_text(encoding="utf-8").splitlines()
    if "web_compat" not in required or len(set(required)) != len(required):
        fail("invalid web compatibility step list")
    # These require the full scenario's proxy fixture and download folder.
    # Neither a skipped zone check nor a local transfer alone proves MOTW.
    required.extend(("program_download_finishes_under_its_own_name",
                     "proxied_program_download_has_internet_zone"))
    for label, result in (("built copy", built), ("installed copy", installed)):
        if not any(
            step.get("name") == "a_video_is_recorded_and_played"
            and step.get("status") == "pass"
            and "h264+ aac+" in step.get("detail", "")
            and "MP4 H.264/AAC: decoded;" in step.get("detail", "")
            for step in result.get("steps", [])
        ):
            fail(f"{label}: the self-test did not confirm H.264 and AAC support")
        media = [step.get("detail", "") for step in result["steps"]
                 if step.get("name") == "a_video_is_recorded_and_played"]
        if len(media) != 1 or "ClearKey MP4: request generated;" not in media[0]:
            fail(f"{label}: no working EME control request")
        for container in ("MP4", "WebM"):
            prefix = f"Widevine {container}: "
            outcomes = [field[len(prefix):] for field in media[0].split("; ")
                        if field.startswith(prefix)]
            if len(outcomes) != 1 or not outcomes[0] or outcomes[0] == "pending":
                fail(f"{label}: missing Widevine {container} probe")
        for name in required:
            statuses = [step.get("status") for step in result.get("steps", [])
                        if step.get("name") == name]
            if statuses != ["pass"]:
                fail(f"{label}: expected one passing {name} step")
    portable = f"VelocityBrowser-{version}-windows-x64.zip"
    setup = f"VelocityBrowser-{version}-setup.exe"
    for name in (setup, portable, "velocity.exe"):
        asset = dist / name
        if asset.is_symlink() or not asset.is_file():
            fail(f"{name} is not in the build")

    # Never publish a CEF executable without its runtime, or a ZIP
    # carrying a different executable from the tested and signed one.
    licenses_bytes = b""
    try:
        with zipfile.ZipFile(dist / portable) as archive:
            required = {"velocity.exe", "libcef.dll", "chrome_elf.dll", "resources.pak",
                        "chrome_100_percent.pak", "chrome_200_percent.pak", "icudtl.dat",
                        "v8_context_snapshot.bin", "vk_swiftshader_icd.json", "CREDITS.html",
                        "LICENSES-THIRD-PARTY.txt", "d3dcompiler_47.dll", "dxcompiler.dll",
                        "vk_swiftshader.dll", "vulkan-1.dll"}
            names_in_zip = archive.namelist()
            if len(names_in_zip) != len({name.lower() for name in names_in_zip}):
                fail("the CEF portable ZIP contains duplicate entries")
            if any(((entry.external_attr >> 16) & 0o170000) == 0o120000 for entry in archive.infolist()):
                fail("the CEF portable ZIP contains a symbolic link")
            missing = required - set(names_in_zip)
            locales = [entry for entry in archive.infolist()
                       if entry.filename.startswith("locales/") and entry.filename.endswith(".pak")]
            if missing or not locales:
                fail(f"the CEF portable ZIP lacks runtime files: {sorted(missing)}")
            if any(archive.getinfo(name).file_size == 0 for name in required) or any(
                entry.file_size == 0 for entry in locales
            ):
                fail("the CEF portable ZIP contains an empty required file")
            damaged = archive.testzip()
            if damaged is not None:
                fail(f"the CEF portable ZIP contains a damaged file: {damaged}")
            exe_digest = hashlib.sha256()
            with archive.open("velocity.exe") as stream:
                for chunk in iter(lambda: stream.read(1 << 20), b""):
                    exe_digest.update(chunk)
            if exe_digest.hexdigest() != sha256_file(dist / "velocity.exe"):
                fail("the portable CEF executable differs from the tested build")
            licenses_bytes = archive.read("LICENSES-THIRD-PARTY.txt")
    except (OSError, zipfile.BadZipFile, KeyError, RuntimeError, zlib.error) as error:
        fail(f"the CEF portable ZIP could not be verified: {error}")

    out.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(dist / setup, out / setup)
    shutil.copyfile(dist / portable, out / portable)
    # Use the exact bytes packaged inside the verified portable ZIP so the
    # standalone asset, SHA256SUMS.txt, and update-manifest.json agree.
    (out / "LICENSES-THIRD-PARTY.txt").write_bytes(licenses_bytes)

    names = [setup, portable, "LICENSES-THIRD-PARTY.txt"]
    manifest = update_manifest(version, out / portable)
    if manifest is not None:
        (out / "update-manifest.json").write_text(
            json.dumps(manifest, indent=1) + "\n", encoding="utf-8"
        )
        names.append("update-manifest.json")
    sums = []
    for name in names:
        digest = sha256_file(out / name)
        sums.append(f"{digest}  {name}")
    (out / "SHA256SUMS.txt").write_text("\n".join(sums) + "\n", encoding="utf-8")

    def steps(data: dict) -> str:
        total = data["passed"] + data["failed"] + data.get("skipped", 0)
        return f"{data['passed']} из {total}"

    def size(name: str) -> str:
        return f"{(out / name).stat().st_size / (1024 * 1024):.2f} МБ"

    # Where the checks ran, as the browser itself reported it.
    environment = built.get("environment", {})
    engine = " ".join(
        part for part in (environment.get("engine"), environment.get("engine_version")) if part
    )
    where = ", ".join(part for part in (environment.get("os"), engine) if part)
    where = f" ({where})" if where else ""
    exe_size, setup_size = size(portable), size(setup)
    built_steps, installed_steps = steps(built), steps(installed)
    checksums = "\n".join(sums)
    signature = signing_note(signing(dist))
    blob = f"https://github.com/{repository}/blob/{commit}"
    changelog = root / "CHANGELOG.md"
    changes = ""
    if changelog.is_file():
        changes = unwrapped(changelog_section(changelog.read_text(encoding="utf-8"), version))
    changes = f"## Что в этой версии\n\n{changes}\n\n" if changes else ""

    engine_name = "Chromium/CEF"
    portable_description = "Браузер вместе с Chromium/CEF: распакуйте весь архив и запустите velocity.exe."
    runtime_note = "Chromium/CEF включён в установщик и ZIP. WebView2 Runtime не требуется."
    manifest_row = (
        "\n| `update-manifest.json` | Список файлов версии для обновления по изменившимся файлам: "
        "браузер скачивает только то, что изменилось (обычно несколько МБ вместо всего установщика). |"
        if manifest is not None
        else ""
    )
    notes = f"""Velocity Browser {version} для Windows 10 и 11 (x64).

## Что скачать

| Файл | Что это |
| --- | --- |
| `{setup}` ({setup_size}) | Установщик. Права администратора не нужны: ставит программу для текущего пользователя и создаёт ярлыки. |
| `{portable}` ({exe_size}) | {portable_description} |
| `LICENSES-THIRD-PARTY.txt` | Лицензии сторонних компонентов. |
| `SHA256SUMS.txt` | Контрольные суммы файлов. |{manifest_row}

## Перед запуском

- {runtime_note}
{signature}
- Обновление: браузер сам сообщает о новой версии и ставит её по кнопке «Обновить» (Настройки → «Основные» → «Обновления»). Начиная с 0.1.94 он скачивает только изменившиеся файлы (обычно несколько МБ) и перезапускается; если так нельзя — скачивает установщик целиком. Можно и вручную — запустить установщик поверх прежней версии; данные сохраняются.
- Установка, обновление и удаление: [docs/INSTALL.md]({blob}/docs/INSTALL.md).

{changes}## Чем проверена эта сборка

Именно эти файлы собраны и проверены в [одном запуске CI]({run_url}){where}:

- сквозной самотест на настоящем {engine_name} — пройдено шагов: {built_steps}. Среди них навигация и вкладки, загрузка файла, блокировка трекера и всплывающих окон, вкладка через прокси с паролем из защищённого хранилища, отказ прокси без перехода на прямое соединение, очистка данных, приватное окно, недоступность команд браузера и внутренних страниц для сайтов;
- установщик: тихая установка, тот же самотест для установленной копии (пройдено шагов: {installed_steps}), удаление с сохранением данных пользователя;
- модульные и интеграционные тесты на Windows и Linux, тесты интерфейса.

Проверка автоматическая, на виртуальной машине. Ручного прогона на компьютерах пользователей не было; известные ограничения перечислены в [docs/LIMITATIONS.md]({blob}/docs/LIMITATIONS.md).

## Контрольные суммы SHA-256

```
{checksums}
```

Собрано из коммита `{commit}`.
"""
    pathlib.Path(str(out) + ".notes.md").write_text(notes, encoding="utf-8")
    print(f"prepared {len(names) + 1} files in {out} for version {version}")


if __name__ == "__main__":
    main()
