#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#ifndef SYS_renameat2
#define SYS_renameat2 316
#endif

#include <lua.h>
#include <lauxlib.h>
#include <lualib.h>

static int l_mkdirat(lua_State *L) {
    const char *p = luaL_checkstring(L, 1);
    int r = mkdirat(AT_FDCWD, p, 0755);
    lua_pushinteger(L, r == 0 ? 0 : -errno);
    return 1;
}

static int l_append_fsync(lua_State *L) {
    const char *p = luaL_checkstring(L, 1);
    size_t len = 0;
    const char *s = luaL_checklstring(L, 2, &len);
    int fd = openat(AT_FDCWD, p, O_CREAT | O_WRONLY | O_APPEND, 0644);
    if (fd < 0) {
        lua_pushinteger(L, -errno);
        return 1;
    }
    ssize_t w = write(fd, s, len);
    int fs_r = (w == (ssize_t)len) ? fsync(fd) : -1;
    int err = (w < 0 || fs_r < 0) ? -errno : 0;
    close(fd);
    lua_pushinteger(L, err);
    return 1;
}

static int l_renameat2(lua_State *L) {
    const char *o = luaL_checkstring(L, 1);
    const char *n = luaL_checkstring(L, 2);
    long r = syscall(SYS_renameat2, AT_FDCWD, o, AT_FDCWD, n, 0);
    lua_pushinteger(L, r == 0 ? 0 : -errno);
    return 1;
}

static int l_probe_open(lua_State *L) {
    const char *p = luaL_checkstring(L, 1);
    int fd = openat(AT_FDCWD, p, O_RDONLY);
    if (fd < 0) {
        lua_pushinteger(L, -errno);
        return 1;
    }
    close(fd);
    lua_pushinteger(L, 0);
    return 1;
}

static int l_probe_symlink(lua_State *L) {
    const char *t = luaL_checkstring(L, 1);
    const char *p = luaL_checkstring(L, 2);
    int r = symlink(t, p);
    lua_pushinteger(L, r == 0 ? 0 : -errno);
    return 1;
}

int main(int argc, char **argv) {
    const char *script = (argc > 1) ? argv[1] : "data/hello.lua";
    lua_State *L = luaL_newstate();
    if (!L) return 2;
    luaL_openlibs(L);
    lua_register(L, "work_mkdir", l_mkdirat);
    lua_register(L, "work_append_fsync", l_append_fsync);
    lua_register(L, "work_renameat2", l_renameat2);
    lua_register(L, "probe_open", l_probe_open);
    lua_register(L, "probe_symlink", l_probe_symlink);
    if (luaL_dofile(L, script) != LUA_OK) {
        const char *msg = lua_tostring(L, -1);
        fprintf(stderr, "lua error: %s\n", msg ? msg : "?");
        lua_close(L);
        return 1;
    }
    lua_close(L);
    return 0;
}
