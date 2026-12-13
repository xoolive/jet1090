from __future__ import annotations

import pickle
from collections.abc import Callable, Sequence
from itertools import batched
from typing import (
    Any,
    cast,
    overload,
)

from . import _rust
from ._rust import (
    aircraft_information,
    decode_1090,
    decode_1090_vec,
    decode_1090_with_reference,
    decode_1090t_vec,
    decode_flarm,
    decode_flarm_vec,
)
from .stubs import (
    DF17_BDS05,
    DF17_BDS65,
    DF20,
    DF21,
    Flarm,
    Message,
    is_bds05,
    is_bds06,
    is_bds08,
    is_bds09,
    is_bds10,
    is_bds17,
    is_bds20,
    is_bds30,
    is_bds40,
    is_bds44,
    is_bds50,
    is_bds60,
    is_bds61,
    is_bds62,
    is_bds65,
    is_df0,
    is_df4,
    is_df5,
    is_df11,
    is_df16,
    is_df17,
    is_df18,
    is_df20,
    is_df21,
)


def unpickle_fun[**P](fun: Callable[P, list[int]]) -> Callable[P, Any]:
    """Wrapper that unpickles the return value from Rust functions.

    The Rust bindings return pickled objects as list[int], which this
    wrapper converts back to the actual Python types.
    """

    def wrapped_fun(*args: P.args, **kwargs: P.kwargs) -> Any:
        int_list = fun(*args, **kwargs)
        return pickle.loads(bytes(int_list))

    return wrapped_fun


# The Rust functions return pickled messages, as lists of bytes
DF20_21 = Callable[[str], DF20 | DF21]
decode_bds05 = cast(
    Callable[[str], DF17_BDS05], unpickle_fun(_rust.decode_bds05)
)
decode_bds10 = cast(DF20_21, unpickle_fun(_rust.decode_bds10))
decode_bds17 = cast(DF20_21, unpickle_fun(_rust.decode_bds17))
decode_bds18 = cast(DF20_21, unpickle_fun(_rust.decode_bds18))
decode_bds19 = cast(DF20_21, unpickle_fun(_rust.decode_bds19))
decode_bds20 = cast(DF20_21, unpickle_fun(_rust.decode_bds20))
decode_bds21 = cast(DF20_21, unpickle_fun(_rust.decode_bds21))
decode_bds30 = cast(DF20_21, unpickle_fun(_rust.decode_bds30))
decode_bds40 = cast(DF20_21, unpickle_fun(_rust.decode_bds40))
decode_bds44 = cast(DF20_21, unpickle_fun(_rust.decode_bds44))
decode_bds45 = cast(DF20_21, unpickle_fun(_rust.decode_bds45))
decode_bds50 = cast(DF20_21, unpickle_fun(_rust.decode_bds50))
decode_bds60 = cast(DF20_21, unpickle_fun(_rust.decode_bds60))
decode_bds65 = cast(
    Callable[[str], DF17_BDS65], unpickle_fun(_rust.decode_bds65)
)


__all__ = [
    "Flarm",
    "Message",
    "aircraft_information",
    "batched",
    "decode",
    "decode_bds05",
    "decode_bds10",
    "decode_bds17",
    "decode_bds20",
    "decode_bds21",
    "decode_bds30",
    "decode_bds40",
    "decode_bds44",
    "decode_bds45",
    "decode_bds50",
    "decode_bds60",
    "decode_bds65",
    "flarm",
    "is_bds05",
    "is_bds06",
    "is_bds08",
    "is_bds09",
    "is_bds10",
    "is_bds17",
    "is_bds20",
    "is_bds30",
    "is_bds40",
    "is_bds44",
    "is_bds50",
    "is_bds60",
    "is_bds61",
    "is_bds62",
    "is_bds65",
    "is_df0",
    "is_df4",
    "is_df5",
    "is_df11",
    "is_df16",
    "is_df17",
    "is_df18",
    "is_df20",
    "is_df21",
]


@overload
def decode(
    msg: str,
    timestamp: None | float = None,
    *,
    reference: None | tuple[float, float] = None,
) -> Message: ...


@overload
def decode(
    msg: list[str],
    timestamp: None | Sequence[float] = None,
    *,
    reference: None | tuple[float, float] = None,
    batch: int = 1000,
    sanitize_commb: bool = False,
) -> list[Message]: ...


def decode(
    msg: str | Sequence[str],
    timestamp: None | float | Sequence[float] = None,
    *,
    reference: None | tuple[float, float] = None,
    batch: int = 1000,
    sanitize_commb: bool = False,
) -> Message | list[Message]:
    """Decode Mode S messages, resolving CPR for timestamped sequences.

    Set ``sanitize_commb=True`` on a timestamp-ordered sequence to apply
    the contextual Comm-B checks used by decode1090. Aircraft state is
    shared across internal batches within this call. By default, all
    decoded Comm-B candidates are returned as before.
    """
    if sanitize_commb and (isinstance(msg, str) or timestamp is None):
        raise ValueError("Comm-B sanitization requires a timestamped sequence")
    if isinstance(msg, str):
        if reference is not None:
            payload = decode_1090_with_reference(msg, reference)
        else:
            payload = decode_1090(msg)

    else:
        if timestamp is not None and isinstance(timestamp, (int, float)):
            raise TypeError("`timestamp` parameter must be a sequence of float")
        if timestamp is not None and len(timestamp) != len(msg):
            raise ValueError("`msg` and `timestamp` must be of the same length")

        batches = list(batched(msg, batch))
        if timestamp is None:
            if reference is not None:
                raise ValueError(
                    "Provide timestamps in order to fully decode positions"
                )
            payload = decode_1090_vec(batches)
        else:
            ts = list(batched(timestamp, batch))
            payload = decode_1090t_vec(
                batches, ts, reference, sanitize_commb=sanitize_commb
            )

    return pickle.loads(bytes(payload))


@overload
def flarm(
    msg: str,
    timestamp: int,
    reference_latitude: float,
    reference_longitude: float,
    *,
    batch: int = 1000,
) -> Flarm: ...


@overload
def flarm(
    msg: Sequence[str],
    timestamp: Sequence[int],
    reference_latitude: Sequence[float],
    reference_longitude: Sequence[float],
    *,
    batch: int = 1000,
) -> list[Flarm]: ...


def flarm(
    msg: str | Sequence[str],
    timestamp: int | Sequence[int],
    reference_latitude: float | Sequence[float],
    reference_longitude: float | Sequence[float],
    *,
    batch: int = 1000,
) -> Flarm | list[Flarm]:
    if isinstance(msg, str):
        if not isinstance(timestamp, int):
            raise TypeError(
                "`timestamp` must be an integer for single-message FLARM decoding"
            )
        if not isinstance(reference_latitude, (int, float)):
            raise TypeError(
                "`reference_latitude` must be a float for single-message FLARM decoding"
            )
        if not isinstance(reference_longitude, (int, float)):
            raise TypeError(
                "`reference_longitude` must be a float for single-message FLARM decoding"
            )
        payload = decode_flarm(
            msg,
            timestamp,
            float(reference_latitude),
            float(reference_longitude),
        )
    else:
        batches = list(batched(msg, batch))
        if isinstance(timestamp, int):
            raise TypeError(
                "`timestamp` must be a sequence for batch FLARM decoding"
            )
        if isinstance(reference_latitude, (int, float)):
            raise TypeError(
                "`reference_latitude` must be a sequence for batch FLARM decoding"
            )
        if isinstance(reference_longitude, (int, float)):
            raise TypeError(
                "`reference_longitude` must be a sequence for batch FLARM decoding"
            )

        timestamp_seq = cast(Sequence[int], timestamp)
        reference_lat_seq = cast(Sequence[float], reference_latitude)
        reference_lon_seq = cast(Sequence[float], reference_longitude)

        t = list(batched(timestamp_seq, batch))
        reflat = list(batched(reference_lat_seq, batch))
        reflon = list(batched(reference_lon_seq, batch))

        payload = decode_flarm_vec(batches, t, reflat, reflon)

    return pickle.loads(bytes(payload))
