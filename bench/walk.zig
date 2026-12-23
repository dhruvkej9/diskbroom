const std = @import("std");
const linux = std.os.linux;
var bytes: u64 = 0;
var count: u64 = 0;
fn walk(fd: i32) void {
    defer _ = linux.close(fd);
    var buf: [8192]u8 align(8) = undefined;
    while (true) {
        const n = linux.getdents64(fd, &buf, buf.len);
        if (n == 0 or n > buf.len) return;
        var i: usize = 0;
        while (i < n) {
            const d: *align(1) linux.dirent64 = @ptrCast(&buf[i]);
            i += d.reclen;
            const name: [*:0]const u8 = @ptrCast(&d.name);
            if (name[0] == '.' and (name[1] == 0 or (name[1] == '.' and name[2] == 0))) continue;
            var s: linux.Statx = undefined;
            if (linux.statx(fd, name, linux.AT.SYMLINK_NOFOLLOW, linux.STATX.BASIC_STATS, &s) != 0) continue;
            bytes += s.blocks * 512;
            count += 1;
            if (s.mode & 0o170000 == 0o040000) {
                const c = linux.openat(fd, name, .{ .DIRECTORY = true, .NOFOLLOW = true, .CLOEXEC = true }, 0);
                if (c < 1 << 31) walk(@intCast(c));
            }
        }
    }
}
pub fn main(init: std.process.Init.Minimal) void {
    var it = init.args.iterate();
    _ = it.next();
    const fd = linux.open(it.next().?, .{ .DIRECTORY = true }, 0);
    walk(@intCast(fd));
    std.debug.print("{d} {d}\n", .{ count, bytes });
}
