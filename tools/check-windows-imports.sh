#!/bin/sh
# check-windows-imports.sh [--desktop] <exe> — every DLL a Windows release exe imports statically must be on an exact
# allowlist: every hook starts nomo.exe and the loader maps each one at start, so a new one fails the build. The
# names come from the PE import table (`llvm-readobj --coff-imports`, from rustup's `llvm-tools`), never from
# strings in the file: packed data can run into a name (webpki's "...issuingdistributionpointntdll.dll" read as
# a DLL in #93's run). Delay-loaded imports cost nothing at start, but their list is exact too, so a new one
# shows up here rather than slipping by. Set LLVM_READOBJ to use another llvm-readobj. An empty import list
# fails too, so a broken parse can never pass. The load config's DependentLoadFlags must be 0x800
# (LOAD_LIBRARY_SEARCH_SYSTEM32, engine/build.rs): static imports come from System32 only, never from beside
# the exe.
# Neither exe may import a function that reads another process's memory (ReadProcessMemory and its kin).
# --desktop: nomo-desktop.exe (NOM-331 ships it), checked against its own exact list (the tray icon's DLLs, no ws2_32).
set -eu
desktop=
[ "${1:-}" = --desktop ] && { desktop=1; shift; }
[ "$#" -eq 1 ] || { echo "usage: $0 [--desktop] <exe>" >&2; exit 2; }
f=$1
readobj=${LLVM_READOBJ:-$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-readobj}

# Each list is exactly what the shipped exe imports (2.5.8 release binaries, f34da74), so a DLL that comes back
# fails here. pdh, powrprof and psapi left nomo.exe with sysinfo (Toolhelp walk #197, CreateProcessW #199, sysinfo
# dev-only). The tray icon's user32/gdi32/comctl32 belong to nomo-desktop.exe, never here (NOM-338/339).
# nomo delay-loads nothing (engine/build.rs): shell32 and oleaut32, which it delay-loaded for sysinfo and
# windows-result (NOM-349), left with sysinfo and process-wrap (AV audit items 1 and 4), so a delay-load showing up
# again fails here. Only KnownDLLs may ever be delay-loaded: the delay-load helper searches beside the exe, which
# the dependent-load flag is not documented to stop, and a KnownDLL always comes from System32. dbghelp.dll is no
# import (std loads it with LoadLibrary only to print a backtrace).
allowed="advapi32.dll api-ms-win-core-synch-l1-2-0.dll bcrypt.dll bcryptprimitives.dll kernel32.dll ntdll.dll userenv.dll ws2_32.dll"
delay_expected=
# Nomo Desktop starts once per sign-in, not per hook: the tray icon's windowing DLLs are fine there, and it links
# shell32 statically (no delay-load). Its own list, not the engine's plus extras: it opens no socket, so no
# ws2_32. msimg32 is muda's: its dark menu-bar painter (platform_impl/windows/dark_menu_bar.rs) calls AlphaBlend,
# which windows-sys links from msimg32.dll. A tray popup never runs that code, but msimg32 is no KnownDLL, so it
# stays static (System32 only, by the flag above) rather than delay-loaded (the helper would also search beside
# the exe).
if [ -n "$desktop" ]; then
  allowed="advapi32.dll api-ms-win-core-synch-l1-2-0.dll bcrypt.dll bcryptprimitives.dll comctl32.dll gdi32.dll kernel32.dll msimg32.dll ntdll.dll shell32.dll user32.dll userenv.dll"
  delay_expected=
fi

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
echo "check-windows-imports: $f delay-loads:" ${delayed:-none}
status=0
for dll in $got; do
  case " $allowed " in
    *" $dll "*) ;;
    *) echo "check-windows-imports: $f imports $dll, which is not on the allowlist" >&2; status=1 ;;
  esac
done
# Sorted the same way as `names`, so one string comparison checks the delay-load list both ways.
want=$(printf '%s\n' $delay_expected | sed '/^$/d' | sort -u)
if [ "$delayed" != "$want" ]; then
  echo "check-windows-imports: $f delay-loads [" $delayed "], expected [" $want "]" >&2
  status=1
fi
# No function that reads another process's memory, or names another process's modules by reading it, is
# imported, statically or delay-loaded (AV audit item 1: a behaviour engine reads them, on LSASS above all, as
# credential theft). Symbol names from the same import table; matched by pattern, so every A/W, K32, Nt/Zw,
# Wow64 and Toolhelp32 form is caught. No names read means a broken parse, which never passes.
syms=$(printf '%s\n' "$dump" | awk '{ sub(/\r$/, "") } $1 == "Symbol:" { print $2 }' | sort -u)
if [ -z "$syms" ]; then
  echo "check-windows-imports: no imported symbols read from $f" >&2
  exit 1
fi
for sym in $syms; do
  case "$sym" in
    *ReadProcessMemory*|*ReadVirtualMemory*|*GetModuleFileNameEx*)
      echo "check-windows-imports: $f imports $sym, which reads another process's memory" >&2; status=1 ;;
  esac
done
flags=$("$readobj" --coff-load-config "$f" | awk '{ sub(/\r$/, "") } $1 == "DependentLoadFlags:" { print $2 }')
echo "check-windows-imports: $f DependentLoadFlags: ${flags:-none}"
if [ "$flags" != 0x800 ]; then
  echo "check-windows-imports: $f DependentLoadFlags is ${flags:-missing}, expected 0x800 (System32 only)" >&2
  status=1
fi
exit "$status"
