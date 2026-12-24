//! Runs drag and drop scripts on libghostty-vt 1.1.0, whose C API leaves drag and drop out.
//!
//! Scripts come from `tests/dnd.rs`, which describes them and runs them on the Rust engine as well.

const std = @import("std");
const vt = @import("ghostty-vt");
const dnd = vt.kitty.dnd;

// The library doesn't export these by name.
const Handler = @FieldType(vt.TerminalStream, "handler");
const DropInput = Parameter(dnd.dropInput, 3);
const DragInput = Parameter(dnd.dragInput, 3);
const DropEvent = @typeInfo(@typeInfo(@typeInfo(@TypeOf(dnd.dropInput)).@"fn".return_type.?).error_union.payload).optional.child;
const OnDrag = @typeInfo(@typeInfo(@FieldType(@FieldType(Handler, "effects"), "drag")).optional.child).pointer.child;
const DragEvent = Parameter(OnDrag, 1);
const Motion = @FieldType(DropInput, "move");
const Position = @FieldType(DragInput, "gesture");

fn Parameter(comptime function: anytype, comptime number: usize) type {
    const T = if (@TypeOf(function) == type) function else @TypeOf(function);
    return @typeInfo(T).@"fn".param_types[number].?;
}

var gpa: std.mem.Allocator = undefined;
var out: std.ArrayList(u8) = .empty;
var pty: std.ArrayList(u8) = .empty;
var last_id: u32 = 0;

fn print(comptime format: []const u8, args: anytype) void {
    out.print(gpa, format, args) catch @panic("OOM");
}

fn hex(bytes: []const u8) void {
    print(" ", .{});
    if (bytes.len == 0) print("-", .{});
    for (bytes) |byte| print("{x:0>2}", .{byte});
}

/// Print what was sent to the program since the last event, as one write.
fn flush() void {
    if (pty.items.len == 0) return;
    print("write", .{});
    hex(pty.items);
    print("\n", .{});
    pty.clearRetainingCapacity();
}

fn mimes(list: anytype) void {
    var it = list.iterator();
    while (it.next()) |mime| hex(mime);
    print("\n", .{});
}

fn index(value: ?u32) void {
    if (value) |i| print(" {}", .{i}) else print(" -", .{});
}

fn writePty(_: *Handler, bytes: []const u8) void {
    pty.appendSlice(gpa, bytes) catch @panic("OOM");
}

fn onDrop(_: *Handler, event: DropEvent) void {
    flush();
    switch (event) {
        .registration => |r| {
            print("registration {}", .{@intFromBool(r.accepting)});
            mimes(r.mimes);
        },
        .acceptance => |a| {
            print("acceptance {}", .{@intFromEnum(a.operation)});
            mimes(a.mimes);
        },
        .data_request => |r| {
            last_id = r.id;
            print("data-request {} {}", .{ r.id, r.mime_index });
            hex(r.mime);
            print("\n", .{});
        },
        .concluded => |operation| print("concluded {}\n", .{@intFromEnum(operation)}),
    }
}

fn onDrag(_: *Handler, event: DragEvent) void {
    flush();
    switch (event) {
        .offers => |on| print("offers {}\n", .{@intFromBool(on)}),
        .image => |i| {
            print("image", .{});
            index(i);
            print("\n", .{});
        },
        .data => |d| {
            print("data {} {}", .{ d.index, @intFromEnum(d.status) });
            hex(d.bytes);
            print("\n", .{});
        },
        .cancel => print("cancel\n", .{}),
        .start => |offer| {
            print("start {} {}", .{ @intFromBool(offer.operations.copy), @intFromBool(offer.operations.move) });
            index(offer.image);
            for (offer.items) |item| {
                print(" item", .{});
                hex(item.mime);
                if (item.pre_sent) |bytes| hex(bytes) else print(" none", .{});
            }
            for (offer.images) |image| {
                print(" image {} {} {} {}", .{ @intFromEnum(image.format), image.width, image.height, image.opacity });
                hex(image.data);
            }
            print("\n", .{});
        },
    }
}

const Words = struct {
    it: std.mem.TokenIterator(u8, .scalar),

    fn next(self: *Words) []const u8 {
        return self.it.next() orelse @panic("a word is missing");
    }

    fn int(self: *Words, comptime T: type) T {
        return std.fmt.parseInt(T, self.next(), 10) catch @panic("not a number");
    }

    fn flag(self: *Words) bool {
        return self.int(u8) != 0;
    }

    fn bytes(self: *Words, arena: std.mem.Allocator) []const u8 {
        return unhex(arena, self.next());
    }

    /// Given as what to subtract from the last request's ID.
    fn id(self: *Words) u32 {
        return last_id -% self.int(u32);
    }

    fn position(self: *Words) Position {
        return .{
            .cell_x = self.int(u32),
            .cell_y = self.int(u32),
            .pixel_x = self.int(i32),
            .pixel_y = self.int(i32),
        };
    }

    fn motion(self: *Words, arena: std.mem.Allocator) Motion {
        const at = self.position();
        const operations = self.int(u32);
        var list: std.ArrayList([]const u8) = .empty;
        while (self.it.next()) |word| list.append(arena, unhex(arena, word)) catch @panic("OOM");
        return .{
            .position = at,
            .operations = .{ .copy = operations & 1 != 0, .move = operations & 2 != 0 },
            .mimes = list.items,
        };
    }
};

fn unhex(arena: std.mem.Allocator, word: []const u8) []const u8 {
    if (std.mem.eql(u8, word, "-")) return "";
    const buffer = arena.alloc(u8, word.len / 2) catch @panic("OOM");
    return std.fmt.hexToBytes(buffer, word) catch @panic("not hex");
}

fn parseDrop(arena: std.mem.Allocator, name: []const u8, words: *Words) ?DropInput {
    if (std.mem.eql(u8, name, "move")) return .{ .move = words.motion(arena) };
    if (std.mem.eql(u8, name, "drop")) return .{ .drop = words.motion(arena) };
    if (std.mem.eql(u8, name, "leave")) return .leave;
    if (std.mem.eql(u8, name, "serve")) return .{ .data = .{ .id = words.id(), .bytes = words.bytes(arena) } };
    if (std.mem.eql(u8, name, "end")) return .{ .end = words.id() };
    if (std.mem.eql(u8, name, "fail")) return .{ .fail = .{ .id = words.id(), .reason = @enumFromInt(words.int(u8)) } };
    return null;
}

fn parseDrag(name: []const u8, words: *Words) ?DragInput {
    if (std.mem.eql(u8, name, "gesture")) return .{ .gesture = words.position() };
    if (std.mem.eql(u8, name, "started")) return .{ .start_result = @enumFromInt(words.int(u8)) };
    if (std.mem.eql(u8, name, "accepted")) {
        const word = words.next();
        if (std.mem.eql(u8, word, "-")) return .{ .accepted = null };
        return .{ .accepted = std.fmt.parseInt(u32, word, 10) catch @panic("not a number") };
    }
    if (std.mem.eql(u8, name, "operation")) return .{ .operation = @enumFromInt(words.int(u8)) };
    if (std.mem.eql(u8, name, "dropped")) return .dropped;
    if (std.mem.eql(u8, name, "finished")) return .{ .finished = words.flag() };
    if (std.mem.eql(u8, name, "request")) return .{ .request_data = words.int(u32) };
    return null;
}

pub fn main(init: std.process.Init) !void {
    gpa = init.gpa;
    var buffer: [64 * 1024]u8 = undefined;
    var reader = std.Io.File.stdin().reader(init.io, &buffer);
    const script = try reader.interface.allocRemaining(gpa, .unlimited);
    defer gpa.free(script);

    // The first line of every case is `new`.
    var cases = std.mem.splitSequence(u8, script, "new ");
    _ = cases.next();
    while (cases.next()) |case| try run(init.io, case);

    var writer = std.Io.File.stdout().writer(init.io, &buffer);
    try writer.interface.writeAll(out.items);
    try writer.interface.flush();
    out.deinit(gpa);
    pty.deinit(gpa);
}

fn run(io: std.Io, case: []const u8) !void {
    var arena_state: std.heap.ArenaAllocator = .init(gpa);
    defer arena_state.deinit();
    const arena = arena_state.allocator();

    last_id = 0;
    print("case\n", .{});
    var terminal: vt.Terminal = try .init(io, gpa, .{ .cols = 80, .rows = 24 });
    defer terminal.deinit(gpa);
    var stream = terminal.vtStream();
    defer stream.deinit();

    var lines = std.mem.tokenizeScalar(u8, case, '\n');
    var first: Words = .{ .it = std.mem.tokenizeScalar(u8, lines.next().?, ' ') };
    if (first.flag()) stream.handler.effects.drop = &onDrop;
    if (first.flag()) stream.handler.effects.drag = &onDrag;
    if (first.flag()) stream.handler.effects.write_pty = &writePty;
    terminal.kitty_dnd_limits = .{ .present_bytes = first.int(usize), .buffered_bytes = first.int(usize) };

    while (lines.next()) |line| {
        var words: Words = .{ .it = std.mem.tokenizeScalar(u8, line, ' ') };
        const name = words.next();
        if (std.mem.eql(u8, name, "feed")) {
            stream.nextSlice(words.bytes(arena));
            flush();
            print("fed\n", .{});
            continue;
        }
        if (std.mem.eql(u8, name, "limits")) {
            terminal.kitty_dnd_limits = .{ .present_bytes = words.int(usize), .buffered_bytes = words.int(usize) };
            continue;
        }

        // As the app does it: write the messages, then handle the event that comes back.
        var messages: std.Io.Writer.Allocating = .init(gpa);
        defer messages.deinit();
        const result = input: {
            const state = terminal.kitty_dnd orelse break :input "inactive";
            if (parseDrop(arena, name, &words)) |value| {
                const event = dnd.dropInput(state, gpa, &messages.writer, value) catch |err| break :input failure(err);
                if (stream.handler.effects.write_pty != null) try pty.appendSlice(gpa, messages.written());
                if (event) |e| if (stream.handler.effects.drop != null) onDrop(&stream.handler, e);
            } else {
                const value = parseDrag(name, &words) orelse @panic("unknown command");
                dnd.dragInput(state, gpa, &messages.writer, value) catch |err| break :input failure(err);
                if (stream.handler.effects.write_pty != null) try pty.appendSlice(gpa, messages.written());
            }
            break :input "ok";
        };
        flush();
        print("{s}\n", .{result});
    }
}

fn failure(err: dnd.InputError) []const u8 {
    return switch (err) {
        error.Inactive => "inactive",
        error.Rejected => "rejected",
        else => @panic("out of memory"),
    };
}
