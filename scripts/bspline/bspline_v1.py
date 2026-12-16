"""Reference implementation of the ROZT ``bspline_displacement_v1`` layer transform.

This module is the executable specification used by docs/design/BSPLINE_TRANSFORM_LAYERS.md. It has no
dependency beyond numpy so that the stitching pipeline can vendor or import it directly.

Convention (pull-back, micrometres):

    t_x = (p_x - origin_um[0]) / spacing_um[0]
    t_y = (p_y - origin_um[1]) / spacing_um[1]
    D(p) = sum_{i in [0, ny), j in [0, nx)} B3(t_x - j) * B3(t_y - i) * ctrl_um[:, i, j]

``B3`` is the uniform cubic B-spline centred on its knot (support [-2, 2]). Control points
outside the stored grid are zero. The content shown at layer-physical point ``p`` is sampled
from the layer at ``p + D(p)``.
"""

from __future__ import annotations

import base64
import json
import math
import zlib
from pathlib import Path

import numpy as np

TYPE = "bspline_displacement_v1"
# Highest min_reader_version understood here (2: summed "levels"; 3: encoded "ctrl_um" grids).
READER_VERSION = 3
# Encoded ctrl_um grids: {"encoding": ..., "shape": [component, (nz,) ny, nx], "data": base64 of the
# zlib-compressed, byte-shuffled little-endian values}. ROZT writes f64 for grids of >= 64 values.
GRID_ENCODINGS = {"f64le_shuffle_zlib_base64": "<f8", "f32le_shuffle_zlib_base64": "<f4"}
MAX_CONTROL_VALUES = 3 * 256 * 256
# ROZT's fold limit for edited grids (BSPLINE_MAX_JACOBIAN_ENTRY in newvolim-protocol).
MAX_JACOBIAN_ENTRY = 0.25


def ctrl_array(ctrl_um):
    """A ``ctrl_um`` value (nested lists or an encoded grid) as a float64 array."""
    if not isinstance(ctrl_um, dict):
        return np.asarray(ctrl_um, dtype=np.float64)
    dtype = GRID_ENCODINGS.get(ctrl_um.get("encoding"))
    if dtype is None:
        raise ValueError("unsupported ctrl_um encoding %r" % ctrl_um.get("encoding"))
    shape = [int(n) for n in ctrl_um["shape"]]
    count = int(np.prod(shape))
    if len(shape) not in (3, 4) or count > MAX_CONTROL_VALUES:
        raise ValueError("bad encoded ctrl_um shape %r" % shape)
    width = np.dtype(dtype).itemsize
    inflater = zlib.decompressobj()
    raw = inflater.decompress(base64.b64decode(ctrl_um["data"], validate=True), count * width)
    if len(raw) != count * width or inflater.unconsumed_tail or not inflater.eof:
        raise ValueError("encoded ctrl_um data does not match its shape")
    values = np.frombuffer(raw, dtype=np.uint8).reshape(width, count).T.copy().view(dtype)
    return values.astype(np.float64).reshape(shape)


def encode_ctrl(ctrl, level=6):
    """The encoded ``ctrl_um`` form of an array (lossless float64). Documents holding one need
    ``min_reader_version`` 3."""
    ctrl = np.ascontiguousarray(ctrl, dtype="<f8")
    shuffled = ctrl.reshape(-1).view(np.uint8).reshape(-1, 8).T.tobytes()
    return {"encoding": "f64le_shuffle_zlib_base64", "shape": [int(n) for n in ctrl.shape],
            "data": base64.b64encode(zlib.compress(shuffled, level)).decode("ascii")}


def b3(u):
    """Centred uniform cubic B-spline basis."""
    a = np.abs(np.asarray(u, dtype=np.float64))
    return np.where(a < 1.0, 2.0 / 3.0 - a * a + 0.5 * a ** 3,
                    np.where(a < 2.0, (2.0 - a) ** 3 / 6.0, 0.0))


def weights(t):
    """Four-tap weights for control indices floor(t)-1 .. floor(t)+2."""
    t = np.asarray(t, dtype=np.float64)
    base = np.floor(t)
    f = t - base
    w0 = (1.0 - f) ** 3 / 6.0
    w1 = (3.0 * f ** 3 - 6.0 * f ** 2 + 4.0) / 6.0
    w2 = (-3.0 * f ** 3 + 3.0 * f ** 2 + 3.0 * f + 1.0) / 6.0
    w3 = f ** 3 / 6.0
    return base.astype(np.int64) - 1, np.stack([w0, w1, w2, w3], axis=-1)


class BSplineDisplacement:
    def __init__(self, origin_um, spacing_um, ctrl_um, axes=("x", "y")):
        self.origin = np.asarray(origin_um, dtype=np.float64)
        self.spacing = np.asarray(spacing_um, dtype=np.float64)
        self.ctrl = np.asarray(ctrl_um, dtype=np.float64)
        self.axes = tuple(axes)
        dims = len(self.axes)
        if dims not in (2, 3) or self.ctrl.ndim != dims + 1 or self.ctrl.shape[0] != dims \
                or self.origin.shape != (dims,) or self.spacing.shape != (dims,):
            raise ValueError("ctrl_um must have shape (dims, [nz,] ny, nx) with one origin and "
                             "spacing per axis (dims = len(axes) = 2 or 3)")
        if np.any(self.spacing <= 0):
            raise ValueError("spacing_um must be positive")
        self.levels = []

    @property
    def shape(self):
        return self.ctrl.shape[1:]

    @property
    def dims(self):
        return len(self.axes)

    @property
    def axis_indices(self):
        """Scene axes (x = 0, y = 1, z = 2) of the field axes, in component order."""
        return [{"x": 0, "y": 1, "z": 2}[name] for name in self.axes]

    @classmethod
    def from_json(cls, value):
        if isinstance(value, (str, Path)):
            value = json.loads(Path(value).read_text())
        if value.get("type") != TYPE:
            raise ValueError("not a %s document" % TYPE)
        if value.get("frame", "layer_physical_um") != "layer_physical_um":
            raise ValueError("unsupported frame %r" % value.get("frame"))
        if value.get("basis", "uniform_cubic_bspline") != "uniform_cubic_bspline":
            raise ValueError("unsupported basis")
        if int(value.get("knot_origin_offset", -1)) != -1:
            raise ValueError("unsupported knot_origin_offset")
        if int(value.get("min_reader_version", 1)) > READER_VERSION:
            raise ValueError("document needs a newer reader (min_reader_version %s)" % value["min_reader_version"])
        ctrl = ctrl_array(value["ctrl_um"])
        if list(ctrl.shape[1:]) != list(value["shape"]):
            raise ValueError("ctrl_um does not match shape")
        axes = value.get("axes", ["x", "y"])
        field = cls(value["origin_um"], value["spacing_um"], ctrl, axes)
        # Further grids over the same axes are summed with the base grid.
        field.levels = [cls(level["origin_um"], level["spacing_um"], ctrl_array(level["ctrl_um"]), axes)
                        for level in value.get("levels", [])]
        return field

    def to_json(self, **extra):
        ny, nx = self.shape
        value = {
            "type": TYPE,
            "frame": "layer_physical_um",
            "axes": list(self.axes),
            "origin_um": [float(v) for v in self.origin],
            "spacing_um": [float(v) for v in self.spacing],
            "shape": [int(ny), int(nx)],
            "ctrl_um": self.ctrl.tolist(),
            "basis": "uniform_cubic_bspline",
            "knot_origin_offset": -1,
        }
        value.update(extra)
        return value

    def knot_positions(self):
        """Physical (x, y) of every control point, shape (ny, nx, 2)."""
        ny, nx = self.shape
        x = self.origin[0] + np.arange(nx) * self.spacing[0]
        y = self.origin[1] + np.arange(ny) * self.spacing[1]
        return np.stack(np.meshgrid(x, y, indexing="xy"), axis=-1)

    def max_jacobian_entry(self):
        return self._max_jacobian_entry() + sum(level._max_jacobian_entry() for level in self.levels)

    def _max_jacobian_entry(self):
        if self.dims == 3:
            padded = np.pad(self.ctrl, ((0, 0), (1, 1), (1, 1), (1, 1)))
            along_x = np.abs(np.diff(padded[:, 1:-1, 1:-1, :], axis=3)) / self.spacing[0]
            along_y = np.abs(np.diff(padded[:, 1:-1, :, 1:-1], axis=2)) / self.spacing[1]
            along_z = np.abs(np.diff(padded[:, :, 1:-1, 1:-1], axis=1)) / self.spacing[2]
            return float(max(along_x.max(), along_y.max(), along_z.max()))
        """Largest neighbour coefficient difference over the knot spacing (both components,
        both grid directions, implicit zero knots outside the grid). It bounds every Jacobian
        entry of D; ROZT keeps edited grids at or below MAX_JACOBIAN_ENTRY so they cannot fold."""
        padded = np.pad(self.ctrl, ((0, 0), (1, 1), (1, 1)))
        along_x = np.abs(np.diff(padded[:, 1:-1, :], axis=2)) / self.spacing[0]
        along_y = np.abs(np.diff(padded[:, :, 1:-1], axis=1)) / self.spacing[1]
        return float(max(along_x.max(), along_y.max()))

    def __call__(self, px, py, pz=None):
        """Displacement in micrometres at layer-physical points given along the field axes:
        (dx, dy) for two axes, (dx, dy, dz) for three (`pz` required)."""
        total = self._grid(px, py, pz)
        for level in self.levels:
            total = total + level._grid(px, py, pz)
        return total

    def _grid(self, px, py, pz=None):
        if self.dims == 3:
            return self._call3(px, py, pz)
        px = np.asarray(px, dtype=np.float64)
        py = np.asarray(py, dtype=np.float64)
        ny, nx = self.shape
        jx, wx = weights((px - self.origin[0]) / self.spacing[0])
        iy, wy = weights((py - self.origin[1]) / self.spacing[1])
        out = np.zeros((2,) + np.broadcast(px, py).shape)
        for a in range(4):
            i = iy + a
            vi = (i >= 0) & (i < ny)
            ic = np.clip(i, 0, ny - 1)
            for b in range(4):
                j = jx + b
                vj = (j >= 0) & (j < nx)
                jc = np.clip(j, 0, nx - 1)
                w = wy[..., a] * wx[..., b] * (vi & vj)
                out += w * self.ctrl[:, ic, jc]
        return out


    def _call3(self, px, py, pz):
        px, py, pz = (np.asarray(v, dtype=np.float64) for v in (px, py, pz))
        nz, ny, nx = self.shape
        jx, wx = weights((px - self.origin[0]) / self.spacing[0])
        iy, wy = weights((py - self.origin[1]) / self.spacing[1])
        kz, wz = weights((pz - self.origin[2]) / self.spacing[2])
        out = np.zeros((3,) + np.broadcast(px, py, pz).shape)
        for e in range(4):
            k = kz + e
            vk = (k >= 0) & (k < nz)
            kc = np.clip(k, 0, nz - 1)
            for a in range(4):
                i = iy + a
                vi = (i >= 0) & (i < ny)
                ic = np.clip(i, 0, ny - 1)
                for b in range(4):
                    j = jx + b
                    vj = (j >= 0) & (j < nx)
                    jc = np.clip(j, 0, nx - 1)
                    w = wz[..., e] * wy[..., a] * wx[..., b] * (vk & vi & vj)
                    out += w * self.ctrl[:, kc, ic, jc]
        return out

    def at_scene(self, physical):
        """Displacement at scene-ordered physical points `physical` (3, ...), returned in scene
        axis order (3, ...): each component lands on its own field axis."""
        physical = np.asarray(physical, dtype=np.float64)
        axes = self.axis_indices
        d = self(*(physical[a] for a in axes))
        out = np.zeros_like(physical)
        for component, axis in enumerate(axes):
            out[axis] = d[component]
        return out


def add_axis(document, axis, low, high, spacing):
    """A three-axis copy of a two-axis `bspline_displacement_v1` document (mirrors ROZT's
    `with_added_axis`): knots along `axis` ("x", "y" or "z") from `low - spacing` covering
    `[low, high]` plus a spare knot, the grid copied to every layer, zero third component."""
    out = json.loads(json.dumps(document))
    nz = int(math.ceil((high - low) / spacing)) + 3
    ctrl = ctrl_array(document["ctrl_um"])
    stacked = np.repeat(ctrl[:, None], nz, axis=1)
    out["ctrl_um"] = np.concatenate([stacked, np.zeros((1,) + stacked.shape[1:])]).tolist()
    out["axes"] = list(document.get("axes", ["x", "y"])) + [axis]
    out["origin_um"] = list(document["origin_um"]) + [low - spacing]
    out["spacing_um"] = list(document["spacing_um"]) + [spacing]
    out["shape"] = [nz] + list(document["shape"])
    return out


def _self_test():
    # Worked example from docs/design/BSPLINE_TRANSFORM_LAYERS.md.
    ctrl = np.zeros((2, 3, 4))
    ctrl[0, 1, 2] = 100.0  # dx at knot (i=1, j=2)
    ctrl[1, 1, 1] = -60.0  # dy at knot (i=1, j=1)
    f = BSplineDisplacement([1000.0, 2000.0], [500.0, 400.0], ctrl)
    d = f(2000.0, 2400.0)  # exactly on knot (j=2, i=1)
    assert np.allclose(d, [100.0 * (2 / 3) ** 2, -60.0 * (1 / 6) * (2 / 3)]), d
    d = f(1875.0, 2500.0)  # t = (1.75, 1.25)
    assert np.allclose(d[0], 100.0 * b3(1.75 - 2) * b3(1.25 - 1))
    assert np.allclose(d[1], -60.0 * b3(1.75 - 1) * b3(1.25 - 1))
    # four-tap weights equal the centred basis
    t = np.linspace(-3, 6, 97)
    j0, w = weights(t)
    for k in range(4):
        assert np.allclose(w[:, k], b3(t - (j0 + k)))
    # A three-axis field with every z layer equal to the two-axis grid equals it where all four
    # z taps are inside the grid.
    deep = BSplineDisplacement([1000.0, 2000.0, -300.0], [500.0, 400.0, 300.0],
                               np.concatenate([np.repeat(ctrl[:, None], 6, axis=1), np.zeros((1, 6, 3, 4))]),
                               axes=("x", "y", "z"))
    assert np.allclose(deep(1875.0, 2500.0, 300.0)[:2], d) and deep(1875.0, 2500.0, 300.0)[2] == 0
    # Encoded grids decode bit for bit; ROZT's fixture (protocol bspline tests) decodes too.
    assert np.array_equal(ctrl_array(encode_ctrl(deep.ctrl)), deep.ctrl)
    fixture = {"encoding": "f64le_shuffle_zlib_base64", "shape": [2, 5, 8], "data":
               "eJxjYBgFQxA0EIAODQcgmIOF4ceHBwwPPvxgYOHgERASEZOQkpFTUFRSVlFVU9fQ1NLW0dXTNzAwNDQyMjY2MTE1NTMzN7ewsLS0srK2trGxtbWzs7d3AAJHIHByOnDgwP79+xnsIWKUAwC19DRX"}
    assert np.array_equal(ctrl_array(fixture).ravel(), np.arange(80) * 0.5 - 3.0)
    return d


if __name__ == "__main__":
    print("worked example D(1875, 2500) =", _self_test())
