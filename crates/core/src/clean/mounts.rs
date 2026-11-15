//! Mount-point detection helpers for step 6c (design §9.1). Lane A; the
//! table itself is [`MountTable`], read through `MountPort`.
//!
//! The two parsers here are pure: the facade (`SystemMounts`) reads the
//! bytes and hands them over. Both fail closed. A line they cannot read,
//! an escape they do not know, a path that is not absolute or not UTF-8,
//! or a table without `/` is an error, never a skipped line: a skipped
//! line would be a mount point the walk does not know about.

use std::io;
use std::path::PathBuf;

pub use super::walk::MountTable;

fn bad(what: &str, line: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("mount table line {}: {what}", line + 1),
    )
}

fn absolute(bytes: Vec<u8>, line: usize) -> io::Result<PathBuf> {
    let text = String::from_utf8(bytes).map_err(|_| bad("the mount point is not UTF-8", line))?;
    if !text.starts_with('/') {
        return Err(bad("the mount point is not an absolute path", line));
    }
    Ok(PathBuf::from(text))
}

fn finish(points: Vec<PathBuf>) -> io::Result<Vec<PathBuf>> {
    if points.iter().any(|p| p.as_os_str() == "/") {
        Ok(points)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the mount table does not list `/`",
        ))
    }
}

/// Decode the kernel's octal escapes (`\040` space, `\011` tab, `\012`
/// newline, `\134` backslash) in one `mountinfo` field.
fn unescape(field: &[u8], line: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while let Some(&b) = field.get(i) {
        if b != b'\\' {
            out.push(b);
            i += 1;
            continue;
        }
        let code = field
            .get(i + 1..i + 4)
            .filter(|d| d.iter().all(|c| (b'0'..=b'7').contains(c)))
            .and_then(|d| std::str::from_utf8(d).ok())
            .and_then(|d| u8::from_str_radix(d, 8).ok())
            .ok_or_else(|| bad("a backslash that is not a three-digit octal escape", line))?;
        out.push(code);
        i += 4;
    }
    Ok(out)
}

/// The mount points in `/proc/self/mountinfo` (Linux; `proc(5)`): field 5
/// of each line, unescaped. Each line must have at least six fields before
/// the ` - ` separator and two after it.
///
/// # Errors
/// `InvalidData` for a malformed line, a bad escape, a mount point that
/// is not an absolute UTF-8 path, or a table without `/`.
pub fn parse_mountinfo(bytes: &[u8]) -> io::Result<Vec<PathBuf>> {
    let mut points = Vec::new();
    for (n, line) in bytes.split(|&b| b == b'\n').enumerate() {
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
        let sep = fields
            .iter()
            .position(|f| *f == b"-")
            .ok_or_else(|| bad("no ` - ` separator", n))?;
        if sep < 6 || fields.len() < sep + 3 {
            return Err(bad("too few fields", n));
        }
        let point = fields.get(4).ok_or_else(|| bad("too few fields", n))?;
        points.push(absolute(unescape(point, n)?, n)?);
    }
    finish(points)
}

/// The mount points in the output of BSD and macOS `mount` with no
/// arguments: `device on /mount/point (type, option, …)`. The options are
/// cut at the last ` (`. Neither the device nor the mount point is escaped,
/// so a line with more than one ` on ` is ambiguous: every reading that
/// gives an absolute path is kept. An extra entry only makes the walk
/// refuse more.
///
/// # Errors
/// `InvalidData` for a line without ` on ` and an options list, with no
/// absolute reading, with a path that is not UTF-8, or a table without `/`.
pub fn parse_bsd_mount(bytes: &[u8]) -> io::Result<Vec<PathBuf>> {
    let mut points = Vec::new();
    for (n, line) in bytes.split(|&b| b == b'\n').enumerate() {
        if line.is_empty() {
            continue;
        }
        let open = line
            .windows(2)
            .rposition(|w| w == b" (")
            .filter(|_| line.ends_with(b")"))
            .ok_or_else(|| bad("no options list", n))?;
        let head = line.get(..open).unwrap_or_default();
        let mut found = false;
        for (at, w) in head.windows(4).enumerate() {
            if w != b" on " {
                continue;
            }
            let rest = head.get(at + 4..).unwrap_or_default();
            if rest.first() == Some(&b'/') {
                points.push(absolute(rest.to_vec(), n)?);
                found = true;
            }
        }
        if !found {
            return Err(bad("no ` on /…` mount point", n));
        }
    }
    finish(points)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    const MOUNTINFO: &[u8] = b"\
22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw
23 22 0:5 / /dev rw,nosuid shared:2 - devtmpfs udev rw,size=1k
40 22 8:1 /home/u/src /home/u/my\\040dir rw,relatime shared:1 - ext4 /dev/sda1 rw
41 22 8:1 /home/u/f /home/u/tab\\011back\\134slash\\012nl rw - ext4 /dev/sda1 rw
42 22 0:6 / /proc rw - proc proc rw
";

    /// P05-TS03 (mount lines): `mountinfo` field 5, with its escapes, and
    /// optional fields of any number before the separator.
    #[test]
    fn ts03_mountinfo_lists_field_five_unescaped() {
        assert_eq!(
            parse_mountinfo(MOUNTINFO).unwrap(),
            paths(&[
                "/",
                "/dev",
                "/home/u/my dir",
                "/home/u/tab\tback\\slash\nnl",
                "/proc",
            ])
        );
        let many = b"1 0 8:1 / / rw a:1 b:2 c:3 - ext4 /dev/sda1 rw\n";
        assert_eq!(parse_mountinfo(many).unwrap(), paths(&["/"]));
    }

    /// P05-TS03: every malformed table is an error, never a skipped line.
    #[test]
    fn ts03_mountinfo_fails_closed() {
        for bad in [
            &b""[..],
            b"\n",
            b"23 22 0:5 / /dev rw - devtmpfs udev rw\n",
            b"22 1 8:1 / / rw shared:1 ext4 /dev/sda1 rw\n",
            b"22 1 8:1 / / - ext4 /dev/sda1 rw\n",
            b"22 1 8:1 / / rw - ext4\n",
            b"22 1 8:1 / / rw - ext4 /dev/sda1 rw\n23 22 0:5 / relative rw - x y rw\n",
            b"22 1 8:1 / / rw - ext4 /dev/sda1 rw\n23 22 0:5 / /a\\04 rw - x y rw\n",
            b"22 1 8:1 / / rw - ext4 /dev/sda1 rw\n23 22 0:5 / /a\\089 rw - x y rw\n",
            b"22 1 8:1 / / rw - ext4 /dev/sda1 rw\n23 22 0:5 / /a\\ rw - x y rw\n",
            b"22 1 8:1 / / rw - ext4 /dev/sda1 rw\n23 22 0:5 / /\xff rw - x y rw\n",
        ] {
            let e = parse_mountinfo(bad).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{bad:?}");
        }
    }

    /// P05-TS03: the macOS `mount` output, including a device with spaces,
    /// a mount point with spaces and parentheses, and options with spaces.
    #[test]
    fn ts03_bsd_mount_lists_mount_points() {
        let text = b"\
/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)
devfs on /dev (devfs, local, nobrowse)
map auto_home on /System/Volumes/Data/home (autofs, automounted, nobrowse)
//sam@nas/share on /Volumes/My Share (1) (smbfs, nodev, nosuid, mounted by sam)
devices -- file:///Users/u/Data/ on /Users/u/DeviceFS (devicefs, local, mounted by u)
";
        assert_eq!(
            parse_bsd_mount(text).unwrap(),
            paths(&[
                "/",
                "/dev",
                "/System/Volumes/Data/home",
                "/Volumes/My Share (1)",
                "/Users/u/DeviceFS",
            ])
        );
    }

    /// P05-TS03: an ambiguous ` on ` keeps every absolute reading.
    #[test]
    fn ts03_bsd_mount_keeps_every_reading_of_an_ambiguous_line() {
        let text = b"/dev/disk1 on / (apfs)\nx on /Volumes/a on /b (apfs)\n";
        assert_eq!(
            parse_bsd_mount(text).unwrap(),
            paths(&["/", "/Volumes/a on /b", "/b"])
        );
    }

    /// P05-TS03: every malformed `mount` output is an error.
    #[test]
    fn ts03_bsd_mount_fails_closed() {
        for bad in [
            &b""[..],
            b"devfs on /dev (devfs)\n",
            b"/dev/disk1 on / (apfs)\ngarbage\n",
            b"/dev/disk1 on / (apfs)\nx on /a\n",
            b"/dev/disk1 on / (apfs)\nx on relative (apfs)\n",
            b"/dev/disk1 on / (apfs)\nx on /\xff (apfs)\n",
        ] {
            let e = parse_bsd_mount(bad).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{bad:?}");
        }
    }
}
