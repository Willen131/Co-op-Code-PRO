"""Exercise the production NSIS upgrade code with isolated physical registry keys and links."""
import os
import runpy
import subprocess
import sys
import tempfile
import uuid
import winreg as reg
from pathlib import Path

build = runpy.run_path(str(Path(__file__).with_name('build-release-v0.2.0.py')))
guid = '5fbfe377-540b-5bd4-acc9-ba74e6ea42f2'
app_id = 'io.coopcode.desktop'
arp = r'Software\Microsoft\Windows\CurrentVersion\Uninstall'
slots = ('CU64', 'CU32', 'LM64', 'LM32')
test_id = uuid.uuid4().hex
root = rf'Software\CoopCodeInstallerTest\{test_id}'


def remove(key):
    try:
        with reg.OpenKey(reg.HKEY_CURRENT_USER, key) as handle:
            for _ in range(reg.QueryInfoKey(handle)[0]):
                remove(key + '\\' + reg.EnumKey(handle, 0))
        reg.DeleteKey(reg.HKEY_CURRENT_USER, key)
    except FileNotFoundError:
        pass


def write(slot, key, **values):
    with reg.CreateKey(reg.HKEY_CURRENT_USER, rf'{root}\{slot}\{key}') as handle:
        for name, value in values.items():
            reg.SetValueEx(handle, name, 0, reg.REG_SZ, str(value))


def entries():
    result = {}
    for slot in slots:
        with reg.OpenKey(reg.HKEY_CURRENT_USER, rf'{root}\{slot}\{arp}') as handle:
            for i in range(reg.QueryInfoKey(handle)[0]):
                name = reg.EnumKey(handle, i)
                with reg.OpenKey(handle, name) as key:
                    result[slot, name] = {k: v for k, v, _ in (reg.EnumValue(key, n) for n in range(reg.QueryInfoKey(key)[1]))}
    return result


def links(work, check=False):
    script = r'''
    $ErrorActionPreference='Stop'
    $ws=New-Object -ComObject WScript.Shell
    $shell=New-Object -ComObject Shell.Application
    $d=$env:COOP_TEST_DIR
    if ($env:CHECK) {
      foreach ($file in Get-ChildItem -LiteralPath $d -Filter '*.lnk' -Recurse) {
        if ($file.BaseName -eq 'Co-op Code (3)') { continue }
        $item=$shell.NameSpace($file.DirectoryName).ParseName($file.Name)
        if ($item.ExtendedProperty('System.AppUserModel.ID') -ne 'io.coopcode.desktop') {throw "AUMID: $file"}
        if ($ws.CreateShortcut($file.FullName).TargetPath -ne "$env:CHECK\coop-desktop.exe") {throw "target: $file"}
      }
    } else {
      foreach ($name in 'LM\Desktop\Co-op Code','CU\Programs\Co-op Code (Beta)','CU\Desktop\Co-op Code (2)','LM\Programs\Co-op Code (Nightly)') {
        $lnk=$ws.CreateShortcut("$d\$name.lnk")
        $lnk.TargetPath="$d\Program Files\coop-code\Co-op Code (Beta).exe"
        $lnk.Save()
      }
      $link=$ws.CreateShortcut("$d\CU\Programs\Co-op Code (3).lnk")
      $link.TargetPath="$d\portable\coop-desktop.exe"
      $link.Save()
    }
    '''
    subprocess.run(['powershell', '-NoProfile', '-NonInteractive', '-Command', script], check=True,
                   env=dict(os.environ, COOP_TEST_DIR=str(work), CHECK=str(check or '')))


def run_case(exe, work, case, stage):
    a, b, c = work / 'Program Files/coop-code', work / 'Programs/Co-op Code', work / '自选 位置'
    for slot in slots:
        write(slot, arp)
        for folder in ('Desktop', 'Programs'):
            (work / slot[:2] / folder).mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, COOP_TEST_DIR=str(work), COOP_INSTALLER_SKIP_SHORTCUTS='0')
    if case == 'clean':
        subprocess.run(f'"{exe}" /S /D={c}', env=env, check=True, timeout=90)
        assert list(entries()) == [('CU64', app_id)]
        links(work, c)
        subprocess.run(f'"{c / "Uninstall-CoopCode.exe"}" /S _?={c}', env=env, check=True, timeout=90)
        assert not entries() and not list(work.rglob('*.lnk'))
        print('clean: 0 -> 1 -> 0', flush=True)
        return
    build['_seed_legacy_electron'](a)
    b.mkdir(parents=True)
    for name in ('coop-desktop.exe', 'coop-server.exe', 'Uninstall-CoopCode.exe', 'resources/web/old.js'):
        (b / name).parent.mkdir(exist_ok=True, parents=True)
        (b / name).write_bytes(b'previous')
    db = (a if case == 'default' else b) / 'userdata/statev2.sqlite'
    before = build['_seed_sqlite_fixture'](db, b'test')
    old_slot = {'fallback': 'CU32', 'custom': 'LM32'}.get(case, 'LM64')
    old_key = '{' + guid + '}' if case == 'custom' else guid
    values = dict(DisplayName='Co-op Code (Beta) 0.1.27', DisplayVersion='0.1.27', Publisher='Co-op Code contributors',
                  UninstallString=f'"{a}\\Uninstall Co-op Code (Beta).exe" /allusers')
    if case in ('default', 'same', 'multi'):
        write(old_slot, rf'Software\{guid}', InstallLocation=a)
    elif case != 'fallback':
        values['InstallLocation'] = f'  "{a}\\\\"  '
    write(old_slot, rf'{arp}\{old_key}', **values)
    native = a if case == 'same' else b
    write('CU64' if old_slot.startswith('LM') else 'LM32', rf'{arp}\{app_id}',
          DisplayName='Co-op Code', InstallLocation=f'"{native}\\"', UninstallString=f'"{native}\\Uninstall-CoopCode.exe"')
    assert len(entries()) == 2
    if case == 'multi':
        write('LM32', rf'{arp}\{app_id}', DisplayName='Co-op Code', InstallLocation=b)
        write('CU32', rf'{arp}\{{{guid}}}', **values)
        write('CU64', rf'{arp}\EarlyTest', DisplayName='Co-op Code 0.2.0',
              UninstallString=f'{b}\\Uninstall-CoopCode.exe /S')
        assert len(entries()) == 5
    links(work)
    portable = work / 'CU/Programs/Co-op Code (3).lnk'
    portable_bytes = portable.read_bytes()
    command = f'"{exe}" /S'
    if case == 'custom':
        command += f' /CURRENTUSER /D={c}'
    if case == 'same':
        sid = subprocess.check_output(['powershell', '-NoProfile', '-Command', '[Security.Principal.WindowsIdentity]::GetCurrent().User.Value'], text=True).strip()
        command += f' /COOP_ELEVATED=1 /COOP_START_INSTALL=1 /LANG=2052 /COOP_SCOPE=all /COOP_OWNER={sid} /D={a}'
    if case.startswith('reject-'):
        marker = case.removeprefix('reject-')
        if marker == 'junction':
            subprocess.run(['cmd', '/d', '/c', 'mklink', '/J', work / 'link', a], check=True, stdout=subprocess.DEVNULL)
            command += f' /D={work / "link"}'
        else:
            (a / marker).write_text('keep')
            command += f' /D={a}'
        assert subprocess.run(command, env=env, timeout=90).returncode != 0
        assert (a / 'resources/app.asar').exists() and len(entries()) == 2
        assert build['sha256_file'](db) == before
        print(f'{marker}: target rejected, both keys retained', flush=True)
        return
    if case == 'protected':
        (b / 'Cargo.toml').write_text('keep')
        (a / 'resources/app.asar.unpacked/inside/userdata').mkdir(parents=True)
        nested_db = a / 'resources/app.asar.unpacked/inside/userdata/statev2.sqlite'
        nested_db.write_bytes(b'preserve')
    write('CU32', rf'{arp}\Other', DisplayName='Co-op Code Tools', InstallLocation=a)
    windows = []
    try:
        if case == 'default':
            fixture = build['build_window_fixture'](work)
            for path in (a / 'Co-op Code (Beta).exe', b / 'coop-desktop.exe', work / 'coop-desktop.exe'):
                windows.append(build['start_window'](fixture, path, work / f'closed-{len(windows)}'))
        subprocess.run(command, env=env, check=True, timeout=90)
        if windows:
            assert windows[2].poll() is None and not (work / 'closed-2').exists()
            assert all(proc.wait(timeout=5) == 0 for proc in windows[:2])
            assert all((work / f'closed-{i}').read_text() == 'closed' for i in (0, 1))
            print('WM_CLOSE: A + B flushed, outside process survived', flush=True)
    finally:
        for proc in windows:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)
    dest = c if case == 'custom' else a
    slot = 'LM64' if case in ('default', 'same', 'protected') else 'CU64'
    rows = entries()
    assert rows.pop(('CU32', 'Other'))['DisplayName'] == 'Co-op Code Tools'
    assert list(rows) == [(slot, app_id)], rows
    row = rows[slot, app_id]
    assert row['InstallLocation'] == str(dest) and row['DisplayVersion'] == '0.2.0' and row['DisplayName'] == 'Co-op Code', row
    assert row['UninstallString'].startswith(f'"{dest}\\Uninstall-CoopCode.exe" ')
    files = [p.relative_to(stage) for p in stage.rglob('*') if p.is_file()]
    assert all((dest / path).read_bytes() == (stage / path).read_bytes() for path in files)
    residue = [f for f in build['LEGACY_ELECTRON_FILES'] + build['LEGACY_ELECTRON_DIRS'] if (a / f).exists()]
    assert residue == (['resources/app.asar.unpacked'] if case == 'protected' else []), residue
    if dest != a:
        assert not a.exists(), list(a.rglob('*'))
    if case == 'protected':
        assert (b / 'coop-desktop.exe').read_bytes() == b'previous' and nested_db.read_bytes() == b'preserve'
    elif case == 'same':
        assert (b / 'coop-desktop.exe').read_bytes() == b'previous'
        assert row['InstallerLanguage'] == '2052'
    else:
        assert not b.exists() if case == 'default' else list(b.iterdir()) == [b / 'userdata']
    assert build['sha256_file'](db) == before
    assert set(work.rglob('*.lnk')) - {portable} == {work / slot[:2] / f / 'Co-op Code.lnk' for f in ('Desktop', 'Programs')}
    links(work, dest)
    print(f'{case}: {5 if case == "multi" else 2} -> 1 {slot}, {dest.name}, DB unchanged, shortcuts 4 -> 2 + AUMID', flush=True)
    if case == 'multi':
        subprocess.run(command, env=env, check=True, timeout=90)
        assert set(entries()) == {('CU32', 'Other'), (slot, app_id)}
        assert build['sha256_file'](db) == before
        links(work, dest)
    subprocess.run(f'{row["QuietUninstallString"]} _?={dest}', env=env, check=True, timeout=90)
    assert list(entries()) == [('CU32', 'Other')] and list(work.rglob('*.lnk')) == [portable]
    assert portable.read_bytes() == portable_bytes
    assert not (dest / 'coop-desktop.exe').exists() and build['sha256_file'](db) == before


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(prefix='coop-upgrade-') as temp:
        if '--full' in sys.argv:
            stage = build['CACHE_STAGE_DIR']
        else:
            stage = Path(temp) / 'stage'
            (stage / 'resources/web').mkdir(parents=True)
            for name in ('coop-desktop.exe', 'coop-server.exe', 'resources/web/index.html'):
                (stage / name).write_bytes(b'new')
        exe = Path(temp) / 'test-setup.exe'
        build['compile_nsis'](build['find_makensis'](None), stage, exe, False, test_id=test_id)
        for case in ('clean', 'same', 'default', 'custom', 'fallback', 'multi', 'protected', 'reject-.git', 'reject-pnpm-workspace.yaml',
                     'reject-statev2.sqlite', 'reject-junction'):
            try:
                run_case(exe, Path(temp) / case, case, stage)
            except Exception:
                for log in Path(temp).rglob('upgrade.log'):
                    print(log.read_text(encoding='utf-16le'))
                raise
            finally:
                remove(root)
                try:
                    reg.DeleteKey(reg.HKEY_CURRENT_USER, r'Software\CoopCodeInstallerTest')
                except OSError:
                    pass  # Other independent test runs may still own subkeys.
    print('PASS: upgrade and uninstall; test keys removed')
