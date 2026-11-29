local method = os.getenv("REQUEST_METHOD") or ""
local query = os.getenv("QUERY_STRING") or ""
local https = os.getenv("HTTPS") or ""
local body = io.stdin:read("*a") or ""

local existing = 0
local f = io.open("/work/counter.txt", "r")
if f then
    for _ in f:lines() do
        existing = existing + 1
    end
    f:close()
end

local mk = work_mkdir("/work/sub")
local app = work_append_fsync("/work/counter.txt", "hit\n")
if app == -30 then
    io.write(string.format(
        "Status: 403\r\nContent-Type: application/json\r\n\r\n{\"erofs\":true,\"counter\":%d}\n",
        existing
    ))
    os.exit(0)
end

local tmpf = io.open("/work/sub/stage.txt", "w")
local rn = -1
if tmpf then
    tmpf:write("ok:" .. tostring(existing + 1) .. "\n")
    tmpf:flush()
    tmpf:close()
    rn = work_renameat2("/work/sub/stage.txt", "/work/sub/live.txt")
end

local cnt = 0
local rf = io.open("/work/counter.txt", "r")
if rf then
    for _ in rf:lines() do
        cnt = cnt + 1
    end
    rf:close()
end

local mkdir_ok = (mk == 0 or mk == -17)
local fsync_ok = (app == 0)
local rename_ok = (rn == 0)
io.write(string.format(
    "Status: 200\r\nContent-Type: application/json\r\n\r\n{\"counter\":%d,\"method\":\"%s\",\"query\":\"%s\",\"https\":\"%s\",\"body\":\"%s\",\"mkdir_ok\":%s,\"rename_ok\":%s,\"fsync_ok\":%s}\n",
    cnt, method, query, https, body,
    tostring(mkdir_ok), tostring(rename_ok), tostring(fsync_ok)
))
