#!/bin/sh
# check-windows-imports.sh [--desktop] <exe> — every DLL a Windows release exe imports statically must be on an exact
# allowlist: every hook starts nomo.exe and the loader maps each one at start, so a new one fails the build. The
# names come from the PE import table (`llvm-readobj --coff-imports`, from rustup's `llvm-tools`), never from
# strings in the file: packed data can run into a name (webpki's "...issuingdistributionpointntdll.dll" read as
# a DLL in #93's run). Delay-loaded imports cost nothing at start; they are printed, not checked. Set
# LLVM_READOBJ to use another llvm-readobj. An empty import list fails too, so a broken parse can never pass.
# --desktop: nomo-desktop.exe (NOM-331 ships it), the engine's list plus the tray icon's own DLLs.
set -eu
desktop=
[ "${1:-}" = --desktop ] && { desktop=1; shift; }
[ "$#" -eq 1 ] || { echo "usage: $0 [--desktop] <exe>" >&2; exit 2; }
f=$1
readobj=${LLVM_READOBJ:-$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-readobj}

# The tray icon's user32/gdi32/comctl32/uxtheme/dwmapi belong to nomo-desktop.exe, never here (NOM-338/339).
# shell32.dll is here only because sysinfo (NOM-321) imports CommandLineToArgvW to split another process's
# command line; as a static import it loads, with user32 and gdi32, at every hook start. It must leave this
# list once nomo delay-loads it (NOM-343). dbghelp.dll is no import today (std loads it with LoadLibrary only
# to print a backtrace); it stays listed so that becoming one is not a failure.
allowed="advapi32.dll api-ms-win-core-synch-l1-2-0.dll bcrypt.dll bcryptprimitives.dll dbghelp.dll kernel32.dll ntdll.dll oleaut32.dll pdh.dll powrprof.dll psapi.dll shell32.dll userenv.dll ws2_32.dll"
# Nomo Desktop starts once per sign-in, not per hook: the tray icon's windowing DLLs are fine there.
[ -z "$desktop" ] || allowed="$allowed comctl32.dll dwmapi.dll gdi32.dll ole32.dll user32.dll uxtheme.dll"

dump=$("$readobj" --coff-imports "$f")
# The DLL names of one kind of block (`Import` or `DelayImport`), lower-cased, sorted, once each (a
# Windows llvm-readobj may end its lines in CRLF).
names() {
  printf '%s\n' "$dump" |
    awk -v block="$1 {" '{ sub(/\r$/, "") } $0 == block { in_block = 1; next } /^\}/ { in_block = 0 } in_block && $1 == "Name:" { print tolower($2) }' |
    sort -u
}
got=$(names Import)
delayed=$(names DelayImport)
if [ -z "$got" ]; then
  echo "check-windows-imports: no imports read from $f" >&2
  exit 1
fi
echo "check-windows-imports: $f imports:" $got
[ -z "$delayed" ] || echo "check-windows-imports: $f delay-loads (not checked):" $delayed
status=0
for dll in $got; do
  case " $allowed " in
    *" $dll "*) ;;
    *) echo "check-windows-imports: $f imports $dll, which is not on the allowlist" >&2; status=1 ;;
  esac
done
exit "$status"
