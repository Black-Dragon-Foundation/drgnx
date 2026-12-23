const std = @import("std");

pub fn build(b: *std.Build) void {
    const root = b.createModule(.{
        .root_source_file = b.path("src/main.zig"),
        .target = b.standardTargetOptions(.{}),
        .optimize = b.standardOptimizeOption(.{}),
    });
    b.installArtifact(b.addExecutable(.{ .name = "fixture", .root_module = root }));
    const tests = b.addRunArtifact(b.addTest(.{ .root_module = root }));
    b.step("test", "Run the tests").dependOn(&tests.step);
}
