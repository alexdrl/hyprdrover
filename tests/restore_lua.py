#!/usr/bin/env python3
"""Runs src/restore/restore.lua against tests/mock_hyprland.lua.

The mock models the two Hyprland behaviours the script supports: groups built
directly (>= 0.56) and groups assembled on a scratch workspace (0.55).

    pip install lupa && python3 tests/restore_lua.py
"""
import pathlib
import sys

import lupa

ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = (ROOT / "src/restore/restore.lua").read_text()
MOCK = (ROOT / "tests/mock_hyprland.lua").read_text()


def run(direct, setup, plan, expect, gom=False, expect_error=None):
    lua = lupa.LuaRuntime(unpack_returned_tuples=True)
    lua.globals().MODE_DIRECT = direct
    mock = lua.execute(MOCK)
    lua.globals().M = mock
    lua.execute(setup)
    lua.execute(f"M.gom = {'true' if gom else 'false'}")
    chunk = f"local D = {plan}\n{SCRIPT}"
    error = None
    for attempt in range(2):  # second run must be a no-op
        ops_before = mock.ops
        try:
            lua.execute(chunk)
        except lupa.LuaError as e:
            error = str(e)
        if attempt == 1 and error is None:
            assert mock.ops == ops_before, f"second run did {mock.ops - ops_before} ops"
    if expect_error:
        assert error and expect_error in error, error
    else:
        assert error is None, error
    for address, want in expect.items():
        got = mock.describe(address)
        assert got == want, f"{address}: got {got}, want {want}"
    assert mock.follows == 0, "a move followed the window (visible workspace changed)"
    assert mock.gom == gom, "group_on_movetoworkspace was not restored"
    return mock.ops


def win(a, ws, fl=False, g=False, x=0, y=0, w=100, h=100):
    wsv = ws if isinstance(ws, int) else f'"{ws}"'
    wid = ws if isinstance(ws, int) else -99
    return (f'{{ a = "{a}", ws = {wsv}, id = {wid}, name = "{ws}", fl = {str(fl).lower()}, '
            f'x = {x}, y = {y}, w = {w}, h = {h}, g = {str(g).lower()} }}')


def plan(wins, groups=(), gom=False):
    gs = ", ".join("{ " + ", ".join(f'"{a}"' for a in g) + " }" for g in groups)
    return (f"{{ gom = {str(gom).lower()}, tmp = 90111, wins = {{ {', '.join(wins)} }}, "
            f"groups = {{ {gs} }} }}")


CASES = []


def case(fn):
    CASES.append(fn)
    return fn


@case
def plain_moves_and_floating(direct):
    run(direct,
        'M.add("a", 1) M.add("b", 1) M.add("c", 5, { floating = true })',
        plan([win("a", 3), win("b", "special:magic"), win("c", 5, fl=True, x=40, y=50, w=640, h=480)]),
        {"a": "3|false|", "b": "special:magic|false|", "c": "5|true|"})


@case
def builds_group_from_scattered_windows(direct):
    run(direct,
        'M.add("a", 1) M.add("b", 2) M.add("c", 3) M.add("x", 4)',
        plan([win("a", 4, g=True), win("b", 4, g=True), win("c", 4, g=True), win("x", 4)],
             groups=[["a", "b", "c"]]),
        {"a": "4|false|a,b,c", "b": "4|false|a,b,c", "c": "4|false|a,b,c", "x": "4|false|"})


@case
def two_groups_on_the_same_special_workspace(direct):
    run(direct,
        'M.add("a", 1) M.add("b", 1) M.add("c", 2) M.add("d", 2)',
        plan([win(a, "special:magic", g=True) for a in "abcd"], groups=[["a", "b"], ["c", "d"]]),
        {"a": "special:magic|false|a,b", "b": "special:magic|false|a,b",
         "c": "special:magic|false|c,d", "d": "special:magic|false|c,d"})


@case
def intact_group_is_only_relocated(direct):
    ops = run(direct,
              'M.add("a", 1) M.add("b", 1) M.group({ "a", "b" })',
              plan([win("a", 7, g=True), win("b", 7, g=True)], groups=[["a", "b"]]),
              {"a": "7|false|a,b", "b": "7|false|a,b"})
    assert ops == 1, ops  # one move drags the whole group


@case
def intact_group_in_place_is_untouched(direct):
    ops = run(direct,
              'M.add("a", 7) M.add("b", 7) M.group({ "a", "b" })',
              plan([win("a", 7, g=True), win("b", 7, g=True)], groups=[["a", "b"]]),
              {"a": "7|false|a,b", "b": "7|false|a,b"})
    assert ops == 0, ops


@case
def drops_extra_member_and_adds_missing_one(direct):
    run(direct,
        'M.add("a", 1) M.add("b", 2) M.add("x", 1) M.group({ "a", "x" })',
        plan([win("a", 1, g=True), win("b", 1, g=True), win("x", 1)], groups=[["a", "b"]]),
        {"a": "1|false|a,b", "b": "1|false|a,b", "x": "1|false|"})


@case
def member_taken_from_another_group(direct):
    run(direct,
        'M.add("a", 1) M.add("b", 2) M.add("y", 2) M.add("z", 2) M.group({ "b", "y", "z" })',
        plan([win("a", 1, g=True), win("b", 1, g=True)], groups=[["a", "b"]]),
        # 0.55 cannot take one window out of a group without focusing it, so
        # the group it came from is dissolved.
        {"a": "1|false|a,b", "b": "1|false|a,b",
         "y": "2|false|y,z" if direct else "2|false|", "z": "2|false|y,z" if direct else "2|false|"})


@case
def standalone_window_leaves_a_group_before_moving(direct):
    run(direct,
        'M.add("a", 1) M.add("b", 1) M.group({ "a", "b" })',
        plan([win("a", 3)]),
        {"a": "3|false|", "b": "1|false|b" if direct else "1|false|"})


@case
def missing_members_are_skipped(direct):
    run(direct,
        'M.add("a", 1) M.add("b", 2)',
        plan([win("a", 2, g=True), win("b", 2, g=True)], groups=[["a", "b", "gone"], ["gone", "a"]]),
        {"a": "2|false|a,b", "b": "2|false|a,b"})


@case
def restores_group_on_movetoworkspace(direct):
    run(direct,
        'M.add("a", 1) M.add("b", 2) M.add("g1", 3) M.add("g2", 3) M.group({ "g1", "g2" })',
        plan([win("a", 3), win("b", 3)], gom=True),
        {"a": "3|false|", "b": "3|false|", "g1": "3|false|g1,g2"},
        gom=True)


@case
def failures_are_reported_not_fatal(direct):
    lua_setup = ('M.add("a", 1) M.add("b", 1) '
                 'local real = hl.dsp.window.float '
                 'hl.dsp.window.float = function(t) error("boom") end')
    run(direct, lua_setup,
        plan([win("a", 2, fl=True), win("b", 2)]),
        {"a": "2|false|", "b": "2|false|"},
        expect_error="hyprdrover:")


if __name__ == "__main__":
    for direct in (True, False):
        for fn in CASES:
            try:
                fn(direct)
            except AssertionError as e:
                print(f"FAIL {fn.__name__} (direct={direct}): {e}")
                sys.exit(1)
            print(f"ok   {fn.__name__} ({'>=0.56' if direct else '0.55'})")
    print(f"{2 * len(CASES)} cases passed")
