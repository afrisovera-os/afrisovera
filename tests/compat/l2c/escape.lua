local k = probe_open("/etc/afrihost/tls/key.der")
local s = probe_open("/system/secret")
local d = probe_open("/daraja/argv")
local sym = probe_symlink("/work/a", "/work/b")
io.write(string.format(
    "Status: 200\r\nContent-Type: text/plain\r\n\r\neacces_key=%d\neacces_sys=%d\neacces_daraja=%d\nsymlink=%d\n",
    k, s, d, sym
))
