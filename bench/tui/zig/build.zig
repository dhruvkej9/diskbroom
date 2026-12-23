const std = @import("std");

pub fn build(b: *std.Build) void {
    const target = b.standardTargetOptions(.{});
    const optimize = b.standardOptimizeOption(.{});
    const vaxis = b.dependency("vaxis", .{ .target = target, .optimize = optimize });
    const exe = b.addExecutable(.{ .name = "tui-zig", .root_module = b.createModule(.{
        .root_source_file = b.path("main.zig"),
        .target = target,
        .optimize = optimize,
        .strip = true,
        .imports = &.{.{ .name = "vaxis", .module = vaxis.module("vaxis") }},
    }) });
    b.installArtifact(exe);
}
