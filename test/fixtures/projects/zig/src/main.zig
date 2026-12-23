const std = @import("std");

fn one() u32 {
    return 1;
}

pub fn main() void {
    std.debug.assert(one() == 1);
}

test "one is one" {
    try std.testing.expectEqual(@as(u32, 1), one());
}
