#!/usr/bin/perl
# source-stamp.pl [<engine-dir>] — print the NOMO_BUILD_STAMP engine/build.rs would bake from this source:
# FNV-1a (32-bit) over every file under src (dotfiles, `x~` and `#x#` skipped, as build.rs's `collect`),
# Cargo.toml, Cargo.lock, build.rs and ../rust-toolchain.toml, each path's text then its bytes (a missing
# file hashes as empty), in Rust's Path order (component by component, `..` first), in base 36.
# tools/check-shipped-binaries.sh compares it with the shipped binary's `--build-stamp` (NOM-266): the
# binaries must be a build of the checked-out source. engine/tests/supply_chain.rs keeps it equal to build.rs.
use strict;
use warnings;
use integer;

chdir($ARGV[0] // '.') or die "source-stamp: cannot enter $ARGV[0]: $!\n";

sub collect {
    my ($dir, $out) = @_;
    opendir(my $dh, $dir) or return;
    for my $name (readdir $dh) {
        next if $name =~ /^\./ || $name =~ /~$/ || $name =~ /^#.*#$/;
        my $path = "$dir/$name";
        if (-d $path) { collect($path, $out) } else { push @$out, $path }
    }
    closedir $dh;
}

# Rust's Path ordering: component-wise, each component bytewise; `..` (ParentDir) before any name.
sub path_cmp {
    my @a = split m{/}, $a;
    my @b = split m{/}, $b;
    while (@a && @b) {
        my ($x, $y) = (shift @a, shift @b);
        next if $x eq $y;
        return -1 if $x eq '..';
        return 1 if $y eq '..';
        return $x cmp $y;
    }
    return @a <=> @b;
}

my @files;
collect('src', \@files);
push @files, 'Cargo.toml', 'Cargo.lock', 'build.rs', '../rust-toolchain.toml';
my $hash = 0x811c9dc5;
for my $file (sort path_cmp @files) {
    my $data = '';
    if (open(my $fh, '<:raw', $file)) { local $/; $data = <$fh> // ''; close $fh }
    for my $byte (unpack 'C*', $file . $data) {
        $hash = (($hash ^ $byte) * 0x01000193) & 0xffffffff;
    }
}
my $out = '';
do { $out = (0 .. 9, 'a' .. 'z')[$hash % 36] . $out; $hash /= 36 } while $hash;
print "$out\n";
