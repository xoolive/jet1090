from pytest import approx

import rs1090


def test_bds20() -> None:
    msg = rs1090.decode("A000083E202CC371C31DE0AA1CCF")
    assert rs1090.is_df20(msg)
    bds20 = msg["bds20"]
    assert bds20 is not None
    assert bds20["callsign"] == "KLM1017"
    msg = rs1090.decode("A0001993202422F2E37CE038738E")
    assert rs1090.is_df20(msg)
    bds20 = msg["bds20"]
    assert bds20 is not None
    assert bds20["callsign"] == "IBK2873"


def test_bds40() -> None:
    msg = rs1090.decode("A000029C85E42F313000007047D3")
    assert rs1090.is_df20(msg)
    bds40 = msg["bds40"]
    assert bds40 is not None
    assert bds40["selected_mcp"] == 3000
    assert bds40["selected_fms"] == 3000
    assert bds40["barometric_setting"] == 1020


def test_bds50() -> None:
    msg = rs1090.decode("A000139381951536E024D4CCF6B5")
    assert rs1090.is_df20(msg)
    bds50 = msg["bds50"]
    assert bds50 is not None
    assert bds50["roll"] == approx(2.11, rel=1e-3)
    assert bds50["track"] == approx(114.2578)
    assert bds50["groundspeed"] == 438
    assert bds50["track_rate"] == 0.125
    assert bds50["TAS"] == 424


def test_bds60() -> None:
    msg = rs1090.decode("A00004128F39F91A7E27C46ADC21")
    assert rs1090.is_df20(msg)
    bds60 = msg["bds60"]
    assert bds60 is not None
    assert bds60["heading"] == approx(42.71484)
    assert bds60["IAS"] == 252
    assert bds60["Mach"] == 0.42
    assert bds60["vrate_barometric"] == -1920
    assert bds60["vrate_inertial"] == -1920


def test_sanitize_commb_default_preserves_valid_bds40() -> None:
    frames = ["a0001838ca380031440000f24177"]
    timestamps = [1_700_000_000.0]
    (filtered,) = rs1090.decode(frames, timestamps)
    (unfiltered,) = rs1090.decode(frames, timestamps, sanitize_commb=False)
    assert rs1090.is_df20(filtered)
    assert rs1090.is_df20(unfiltered)
    assert "bds21" not in filtered
    assert unfiltered["bds21"] is not None
    assert filtered["bds40"] == unfiltered["bds40"]


def test_sanitize_commb_uses_cpr_state_across_batches() -> None:
    frames = [
        "8d40621d58c382d690c8ac2863a7",  # aircraft position, CPR even
        "8d40621d58c386435cc412692ad6",  # aircraft position, CPR odd
        "a000183858c382d690c8acff1bc5",  # matching Comm-B BDS 0,5
        "a000183858c3821690c8ac01a615",  # same altitude, CPR far away
    ]
    timestamps = [1_700_000_000.0 + offset for offset in range(len(frames))]
    filtered = rs1090.decode(frames, timestamps, batch=1)
    unfiltered = rs1090.decode(
        frames, timestamps, batch=1, sanitize_commb=False
    )

    assert len(filtered) == len(unfiltered) == 4
    assert filtered[:2] == unfiltered[:2]
    near, far = filtered[2:]
    assert rs1090.is_df20(near)
    assert rs1090.is_df20(far)
    assert "bds05" in unfiltered[3]
    assert "bds05" in near
    assert "bds05" not in far


def test_sanitize_commb_does_not_change_untimed_decoding() -> None:
    frame = "a0001838ca380031440000f24177"
    single = rs1090.decode(frame)
    (batched,) = rs1090.decode([frame])
    assert batched == single
    assert rs1090.is_df20(batched)
    assert batched["bds21"] is not None
