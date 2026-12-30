-- hyprdrover single-pass restore. Runs INSIDE Hyprland through `hyprctl eval`.
--
-- Rust prepends `local D = { ... }` with the plan:
--   D.gom    original value of group.group_on_movetoworkspace (restored at the end)
--   D.tmp    first id of the scratch workspaces used to assemble groups on
--            Hyprland builds without `HL.Group:add` (< 0.56)
--   D.wins   { a = live address, ws = move target (number or "special:x"),
--              id = saved workspace id, name = saved workspace name,
--              fl = floating, x, y, w, h, g = saved as member of a group }
--   D.groups { { live addresses in tab order }, ... }
--
-- Everything happens in one compositor event, so no intermediate state is ever
-- rendered and nothing here moves the focus or the visible workspace. Each step
-- first looks at the live state and does nothing when it is already right, so
-- the script can be run again whenever a launched window shows up.

local errs = {}

local function note(e)
    errs[#errs + 1] = tostring(e)
end

-- Build and run one dispatcher. Never raises.
local function run(make)
    local ok, r = pcall(function()
        return hl.dispatch(make())
    end)
    if not ok then
        note(r)
        return false
    end
    if type(r) == "table" and r.ok == false then
        note(r.error)
        return false
    end
    return true
end

local function sel(a)
    return "address:" .. a
end

local function win(a)
    return hl.get_window(sel(a))
end

-- Number of windows in the window's group, 0 when it is not grouped.
local function gsize(a)
    local w = win(a)
    local g = w and w.group
    return g and g.size or 0
end

local function set_gom(v)
    pcall(hl.config, { group = { group_on_movetoworkspace = v } })
end

local function move_ws(a, target)
    return run(function()
        return hl.dsp.window.move({ workspace = target, follow = false, window = sel(a) })
    end)
end

local function toggle_group(a)
    return run(function()
        return hl.dsp.group.toggle({ window = sel(a) })
    end)
end

-- Take a window out of its group. `window.move({ out_of_group = true })` is not
-- used: it focuses the window and so changes the visible workspace. Hyprland
-- 0.55 has no `HL.Group:remove`, so there the whole group is dissolved.
local function leave_group(a)
    local w = win(a)
    local g = w and w.group
    if g and g.remove ~= nil then
        local ok, e = pcall(function() g:remove(w) end)
        if not ok then
            note(e)
        end
        return ok
    end
    return toggle_group(a)
end

-- True when the live group of `lead` is exactly `set` (no more, no fewer).
local function group_is(lead, set, count)
    local w = win(lead)
    local g = w and w.group
    if not g or g.size ~= count then
        return false
    end
    for _, m in ipairs(g.members) do
        if not set[m.address] then
            return false
        end
    end
    return true
end

-- Hyprland >= 0.56: windows can be put into a group directly.
local function regroup_direct(live, set)
    local lead = live[1]
    local g = win(lead).group
    if g then
        for _, m in ipairs(g.members) do
            if not set[m.address] then
                pcall(function() g:remove(m) end)
            end
        end
    end
    if gsize(lead) == 0 then
        toggle_group(lead)
    end
    g = win(lead).group
    if not g then
        note("could not create a group for " .. lead)
        return
    end
    for i = 2, #live do
        local m = win(live[i])
        local mg = m and m.group
        if m and mg ~= g then
            if mg and mg.size > 1 then
                leave_group(live[i])
            end
            local ok, e = pcall(function() g:add(win(live[i])) end)
            if not ok then
                note(e)
            end
        end
    end
end

-- Hyprland 0.55: the only way to add an already-open window to a group is
-- `group_on_movetoworkspace`, which merges a window moved into a workspace
-- whose only occupant is a group. Assemble the group on an empty scratch
-- workspace; the placement pass then moves it whole to its destination.
local function regroup_scratch(live, scratch)
    local lead = live[1]
    if gsize(lead) > 1 then
        toggle_group(lead) -- dissolve where it is, so the lead travels alone
    end
    set_gom(false)
    move_ws(lead, scratch)
    if gsize(lead) == 0 then
        toggle_group(lead)
    end
    if gsize(lead) == 0 then
        note("could not create a group for " .. lead)
        return
    end
    set_gom(true)
    for i = 2, #live do
        local a = live[i]
        if gsize(a) > 1 then
            leave_group(a)
        end
        local before = gsize(lead)
        move_ws(a, scratch)
        if gsize(lead) <= before then
            note("window " .. a .. " did not join the group of " .. lead)
        end
    end
    set_gom(false)
end

local function has_group_add(lead)
    local w = win(lead)
    local g = w and w.group
    return g ~= nil and g.add ~= nil
end

local function on_saved_ws(w, t)
    local ws = w.workspace
    if not ws then
        return false
    end
    if t.id >= 0 then
        return ws.id == t.id
    end
    return ws.name == t.name
end

-- ---- 1. groups ----
for gi, members in ipairs(D.groups) do
    local live, set = {}, {}
    for _, a in ipairs(members) do
        if win(a) then
            live[#live + 1] = a
            set[a] = true
        end
    end
    if #live >= 2 and not group_is(live[1], set, #live) then
        local lead = live[1]
        local direct = has_group_add(lead)
        if not direct and gsize(lead) == 0 then
            -- Not grouped yet, so the API can't be probed on it: make the
            -- group now (both strategies need the lead to be one anyway).
            toggle_group(lead)
            direct = has_group_add(lead)
        end
        if direct then
            regroup_direct(live, set)
        else
            regroup_scratch(live, D.tmp + gi)
        end
    end
end

-- ---- 2. placement ----
set_gom(false) -- a plain move must never merge into a group at the destination
for _, t in ipairs(D.wins) do
    local w = win(t.a)
    if w then
        -- Saved on its own but currently a tab of some group (e.g. it was
        -- auto-grouped when it opened): take it out, or moving it would drag
        -- the whole group along.
        if not t.g and gsize(t.a) > 1 then
            leave_group(t.a)
            w = win(t.a)
        end
        if w and not on_saved_ws(w, t) then
            move_ws(t.a, t.ws)
            w = win(t.a)
        end
        if w and w.floating ~= t.fl then
            run(function()
                return hl.dsp.window.float({ action = t.fl and "enable" or "disable", window = sel(t.a) })
            end)
            w = win(t.a)
        end
        if w and t.fl then
            -- Resize first: a resize keeps the center of the window, so it
            -- also changes the position.
            if w.size.x ~= t.w or w.size.y ~= t.h then
                run(function()
                    return hl.dsp.window.resize({ x = t.w, y = t.h, window = sel(t.a) })
                end)
                w = win(t.a)
            end
            if w and (w.at.x ~= t.x or w.at.y ~= t.y) then
                run(function()
                    return hl.dsp.window.move({ x = t.x, y = t.y, window = sel(t.a) })
                end)
            end
        end
    end
end
set_gom(D.gom)

if #errs > 0 then
    error("hyprdrover: " .. table.concat(errs, " | "), 0)
end
