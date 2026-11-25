# SPDX-FileCopyrightText: 2026 Lauterbach GmbH
# SPDX-License-Identifier: Apache-2.0

"""Offline regression checks for the set_running.cmm PRACTICE syntax."""

from pathlib import Path


SCRIPT = (
    Path(__file__).resolve().parents[1]
    / "skills"
    / "lauterbach-trace32-debug-basic"
    / "scripts"
    / "set_running.cmm"
)


def test_wait_loop_parenthesizes_each_logical_operand():
    text = SCRIPT.read_text(encoding="utf-8")
    assert "WHILE (STATE.RUN())&&(OS.TIMER()<&deadline)" in text
    assert "IF (STATE.RUN())&&(OS.TIMER()>=&deadline)" in text
    assert "WHILE STATE.RUN() && " not in text
    assert "IF STATE.RUN() && " not in text


def test_running_script_uses_pc_for_display_and_pp_for_symbol_lookup():
    text = SCRIPT.read_text(encoding="utf-8")
    assert 'PRINT "PC: " Register(PC)' in text
    assert 'PRINT "Stopped at PC: " Register(PC) " in " sYmbol.FUNCTION(PP())' in text
    assert "Register(PP)" not in text


def test_running_script_keeps_the_bounded_one_second_polling_contract():
    text = SCRIPT.read_text(encoding="utf-8")
    assert "&wait>30000." in text
    assert "WAIT 1.s" in text
    assert "Status: timeout" in text
