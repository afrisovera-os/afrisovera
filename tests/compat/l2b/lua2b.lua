-- lua2b (Daraja L2b): dynamic polyglot Lua 5.4.7 CLI (`lua` -> `liblua.so` -> `ld-musl-x86_64.so.1`).
-- Exercises coroutines, closures, tables, math, /work file round-trip, and deterministic error handling.
local function make_acc(init)
    local acc = init
    return function(delta)
        acc = acc + delta
        return acc
    end
end

local a = make_acc(10)
assert(a(5) == 15 and a(7) == 22)

local co = coroutine.create(function(n)
    for i = 1, n do
        coroutine.yield(i * i)
    end
    return "done"
end)

local squares = {}
while true do
    local ok, val = coroutine.resume(co, 5)
    assert(ok)
    if val == "done" then break end
    squares[#squares + 1] = val
end
print("squares", table.concat(squares, ","))
print("math", string.format("%.6f|%.6f|%d", math.sin(math.pi / 6), math.sqrt(2), math.floor(17 / 3)))

local fw = assert(io.open("work/l2b_lua.txt", "w"))
fw:write("karibu-lua2b\n")
fw:close()

local fr = assert(io.open("work/l2b_lua.txt", "r"))
local got = fr:read("*l")
fr:close()
os.remove("work/l2b_lua.txt")

assert(got == "karibu-lua2b")
print("work_io", got)

local ok, err = pcall(function() error("l2b_err") end)
print("pcall", ok, (err:gsub("^.-:%d+: ", "")))
print("lua2b: PASS")
os.exit(0)
