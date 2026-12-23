const std = @import("std");
const vaxis = @import("vaxis");

pub fn main(init: std.process.Init) !void {
    const alloc = init.gpa;
    var buffer: [16384]u8 = undefined;
    var tty = try vaxis.Tty.init(init.io, &buffer);
    defer tty.deinit();
    var vx = try vaxis.init(init.io, alloc, init.environ_map, .{});
    defer vx.deinit(alloc, tty.writer());
    try vx.resize(alloc, tty.writer(), .{ .rows = 34, .cols = 128, .x_pixel = 0, .y_pixel = 0 });
    var text: [28][2][96]u8 = undefined;
    var bar: [40 * 3]u8 = undefined;
    for (0..40) |i| bar[i * 3 ..][0..3].* = "█".*;
    for (0..3000) |frame| {
        const cur = frame % 200;
        const top = cur -| 27;
        const win = vx.window();
        win.clear();
        _ = win.printSegment(.{ .text = "diskbroom bench", .style = .{ .bold = true } }, .{});
        for (0..28) |y| {
            const i = top + y;
            const bg: vaxis.Color = if (i == cur) .{ .index = 236 } else .default;
            const name = try std.fmt.bufPrint(&text[y][0], "/home/user/project-{d}/node_modules", .{i});
            const mb = try std.fmt.bufPrint(&text[y][1], "{d:>8} MB", .{(200 - i) * 7});
            const w = 40 * (200 - i) / 200;
            const row = win.child(.{ .y_off = @intCast(2 + y), .height = 1 });
            row.fill(.{ .style = .{ .bg = bg } });
            _ = row.printSegment(.{ .text = "■", .style = .{ .fg = .{ .index = @intCast(33 + i % 6) }, .bg = bg } }, .{});
            _ = row.printSegment(.{ .text = name, .style = .{ .bg = bg, .bold = i == cur } }, .{ .col_offset = 2 });
            _ = row.printSegment(.{ .text = bar[0 .. w * 3], .style = .{ .fg = .{ .index = 36 }, .bg = bg } }, .{ .col_offset = 62 });
            _ = row.printSegment(.{ .text = mb, .style = .{ .bg = bg, .bold = i == cur } }, .{ .col_offset = 102 });
        }
        try vx.render(tty.writer());
        try tty.writer().flush();
    }
}
