-- Minimal model of the Hyprland Lua API used by src/restore/restore.lua.
-- MODE_DIRECT = true models Hyprland >= 0.56 (HL.Group:add / :remove);
-- false models 0.55, where groups can only grow via group_on_movetoworkspace.
local M = { windows = {}, gom = false, follows = 0, ops = 0 }

local function ws_of(v)
    if type(v) == "number" then return { id = v, name = tostring(v) } end
    return { id = -99, name = v }
end

local Group = {}
local function group_proxy(g)
    return setmetatable({}, {
        __index = function(_, k)
            if k == "size" then return #g.members end
            if k == "members" then
                local out = {}
                for i, w in ipairs(g.members) do out[i] = M.proxy(w) end
                return out
            end
            if MODE_DIRECT and k == "add" then
                return function(_, wp)
                    local w = M.windows[wp.address]
                    if w.group == g then return end
                    if w.group then Group.remove(w.group, w) end
                    g.members[#g.members + 1] = w
                    w.group = g
                    w.ws = g.members[1].ws
                end
            end
            if MODE_DIRECT and k == "remove" then
                return function(_, wp) Group.remove(g, M.windows[wp.address]) end
            end
            return nil
        end,
        __eq = function(a, b) return rawget(a, "_g") == rawget(b, "_g") end,
        _g = g,
    })
end
function Group.remove(g, w)
    for i, m in ipairs(g.members) do
        if m == w then table.remove(g.members, i) break end
    end
    w.group = nil
end

function M.proxy(w)
    return setmetatable({}, {
        __index = function(_, k)
            if k == "address" then return w.address end
            if k == "workspace" then return w.ws end
            if k == "floating" then return w.floating end
            if k == "at" then return { x = w.x, y = w.y } end
            if k == "size" then return { x = w.w, y = w.h } end
            if k == "group" then
                if not w.group then return nil end
                local p = group_proxy(w.group)
                rawset(p, "_g", w.group)
                return p
            end
        end,
    })
end

function M.add(address, ws, opts)
    opts = opts or {}
    M.windows[address] = {
        address = address, ws = ws_of(ws), floating = opts.floating or false,
        x = opts.x or 0, y = opts.y or 0, w = opts.w or 100, h = opts.h or 100,
    }
end

function M.group(addresses)
    local g = { members = {} }
    for _, a in ipairs(addresses) do
        local w = M.windows[a]
        g.members[#g.members + 1] = w
        w.group = g
    end
end

local function target(t)
    local a = t.window:match("^address:(.+)$")
    return M.windows[a]
end

-- "Visible" units on a workspace: a group counts once.
local function units(ws)
    local seen, n, first = {}, 0, nil
    for _, w in pairs(M.windows) do
        if w.ws.id == ws.id and w.ws.name == ws.name then
            local key = w.group or w
            if not seen[key] then
                seen[key] = true
                n = n + 1
                first = w
            end
        end
    end
    return n, first
end

hl = { dsp = { window = {}, group = {} } }

function hl.get_window(selector)
    local w = M.windows[selector:match("^address:(.+)$")]
    return w and M.proxy(w) or nil
end

function hl.dispatch(action)
    M.ops = M.ops + 1
    return action()
end

function hl.config(t)
    if t.group and t.group.group_on_movetoworkspace ~= nil then
        M.gom = t.group.group_on_movetoworkspace
    end
end

function hl.dsp.window.move(t)
    return function()
        local w = target(t)
        if not w then return { ok = false, error = "window not found" } end
        if t.workspace ~= nil then
            if t.follow ~= false then M.follows = M.follows + 1 end
            local ws = ws_of(t.workspace)
            local n, first = units(ws)
            local moving = w.group and w.group.members or { w }
            if M.gom and n == 1 and first.group and first.group ~= w.group then
                local g = first.group
                for _, m in ipairs({ table.unpack(moving) }) do
                    if m.group then Group.remove(m.group, m) end
                    g.members[#g.members + 1] = m
                    m.group = g
                    m.ws = ws
                end
            else
                for _, m in ipairs(moving) do m.ws = ws end
            end
        elseif t.out_of_group then
            if w.group then Group.remove(w.group, w) end
        elseif t.x then
            w.x, w.y = t.x, t.y
        else
            return { ok = false, error = "unrecognized arguments" }
        end
        return { ok = true }
    end
end

function hl.dsp.window.resize(t)
    return function()
        local w = target(t)
        w.w, w.h = t.x, t.y
        return { ok = true }
    end
end

function hl.dsp.window.float(t)
    return function()
        local w = target(t)
        if t.action == "enable" then w.floating = true
        elseif t.action == "disable" then w.floating = false
        else w.floating = not w.floating end
        return { ok = true }
    end
end

function hl.dsp.group.toggle(t)
    return function()
        local w = target(t)
        if w.group then
            for _, m in ipairs({ table.unpack(w.group.members) }) do m.group = nil end
        else
            w.group = { members = { w } }
        end
        return { ok = true }
    end
end

-- Describe a window for assertions: "ws|floating|members in tab order".
function M.describe(address)
    local w = M.windows[address]
    local members = {}
    if w.group then
        for i, m in ipairs(w.group.members) do members[i] = m.address end
    end
    return w.ws.name .. "|" .. tostring(w.floating) .. "|" .. table.concat(members, ",")
end

return M
