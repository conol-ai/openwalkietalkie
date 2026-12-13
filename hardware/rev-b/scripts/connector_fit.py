# SPDX-License-Identifier: MIT
"""Rev B connector studies, in the archived BodyV6.13 frame (mm).

Use CPython 3.13 and cadquery-ocp-novtk 8.0.1.1.0. No network. --export
requires a NEW directory. All exported solids are engineering studies under
CERN-OHL-P-2.0. Nothing in the production archive is overwritten.
"""

import argparse
import hashlib
import json
import math
import re
from pathlib import Path

from OCP.Bnd import Bnd_Box
from OCP.BRep import BRep_Builder
from OCP.BRepAlgoAPI import BRepAlgoAPI_Common, BRepAlgoAPI_Cut
from OCP.BRepBndLib import BRepBndLib
from OCP.BRepBuilderAPI import BRepBuilderAPI_Transform
from OCP.BRepCheck import BRepCheck_Analyzer
from OCP.BRepExtrema import BRepExtrema_DistShapeShape
from OCP.BRepFilletAPI import BRepFilletAPI_MakeFillet
from OCP.BRepGProp import BRepGProp
from OCP.BRepPrimAPI import BRepPrimAPI_MakeBox, BRepPrimAPI_MakeCylinder
from OCP.gp import gp_Ax2, gp_Dir, gp_Pnt, gp_Trsf
from OCP.GProp import GProp_GProps
from OCP.IFSelect import IFSelect_RetDone
from OCP.STEPControl import STEPControl_AsIs, STEPControl_Reader, STEPControl_Writer
from OCP.TopAbs import TopAbs_EDGE, TopAbs_SOLID
from OCP.TopExp import TopExp_Explorer
from OCP.TopoDS import TopoDS, TopoDS_Compound

REV = Path(__file__).resolve().parents[1]
A = REV.parent / "rev-a"
R6 = A / "pcb-release-bodyv6.13-20260923-r6"
CASE = A / "mechanical-source/case/BodyV6.13.step"
ASSEMBLY = REV / "3d/bodyv6.13-revb-fit-assembly.step"
MAIN = REV / "main/main-revb.kicad_pcb"
ENC = R6 / "encoder/encoder-45deg.kicad_pcb"
FLEX = A / "mechanical-source/display/FPC3-H0175Y003MT006-1_V0.dxf"
HRO = REV / "models/TYPE-C-31-M-12.step"
FH = REV / "models/FH34SRJ-4S-0.5SH_99_.step"
CONCEPT = R6 / "assembly-notes/cable-concept.json"
RADIUS = 0.70
TOL = 1e-6


def require(ok, why):
    if not ok:
        raise ValueError(why)


def verify_source():
    tracked = json.loads((REV / "manifest.json").read_text())
    models = json.loads((REV / "models/manifest.json").read_text())["models"]
    for p, h in {
        CASE: tracked["case"]["sha256"],
        MAIN: tracked["boards"]["main"]["sha256"],
        HRO: models[HRO.stem]["sha256"],
        FH: models[FH.stem]["sha256"],
        FLEX: "1fa48155fac36343fb971ff52586c08669e560e3fa2cfef56c74e5e71261d1cf",
        ASSEMBLY: "91da7e697d050402d2c3a53dd3e6b93facfc5d9ef3f1a3ce4541b70e2e115de2",
    }.items():
        require(
            hashlib.sha256(p.read_bytes()).hexdigest() == h,
            f"{p.name} changed, re-establish datums",
        )


def bounds(s):
    b = Bnd_Box()
    BRepBndLib.AddOptimal_s(s, b, False, False)
    return tuple(round(x, 6) for p in [b.CornerMin(), b.CornerMax()] for x in p.Coord())


def volume(s):
    p = GProp_GProps()
    BRepGProp.VolumeProperties_s(s, p)
    return p.Mass()


def walk(s, kind=TopAbs_SOLID):
    e = TopExp_Explorer(s, kind)
    while e.More():
        yield e.Current()
        e.Next()


def read(file):
    r = STEPControl_Reader()
    require(r.ReadFile(str(file)) == IFSelect_RetDone and r.TransferRoots(), file.name)
    return list(walk(r.OneShape()))


def compound(shapes):
    b = BRep_Builder()
    item = TopoDS_Compound()
    b.MakeCompound(item)
    for s in shapes:
        b.Add(item, s)
    return item


def export(path, shapes):
    group = compound(shapes)
    w = STEPControl_Writer()
    require(
        w.Transfer(group, STEPControl_AsIs) == IFSelect_RetDone
        and w.Write(str(path)) == IFSelect_RetDone,
        path.name,
    )
    back = read(path)
    require(
        len(back) == len(list(walk(group)))
        and all(BRepCheck_Analyzer(s).IsValid() for s in back),
        path.name,
    )
    for before, after in zip(walk(group), back, strict=True):
        require(
            max(abs(x - y) for x, y in zip(bounds(before), bounds(after), strict=True))
            < 1e-5,
            path.name,
        )
        require(abs(volume(before) - volume(after)) < 1e-5, path.name)
    return back


def separation(a, b):
    t = BRepExtrema_DistShapeShape(a, b)
    require(t.IsDone(), "distance")
    return t.Value()


def boolean(op, a, b):
    t = op(a, b)
    require(t.IsDone(), "boolean")
    if op is BRepAlgoAPI_Cut:
        t.SimplifyResult()
    return t.Shape()


def overlap(a, b):
    return abs(volume(boolean(BRepAlgoAPI_Common, a, b)))


def box(*b):
    return BRepPrimAPI_MakeBox(gp_Pnt(*b[:3]), gp_Pnt(*b[3:])).Shape()


def move(s, *tx):
    t = gp_Trsf()
    t.SetValues(*tx)
    return BRepBuilderAPI_Transform(s, t, True).Shape()


def wall_gauge(x0, y0, x1, y1, r):
    """Uniform through-wall profile for a corner sensitivity check."""
    require(0 < r < min(x1 - x0, y1 - y0) / 2, "invalid gauge radius")
    hole = box(x0, y0, 46.4, x1, y1, 47.6)
    mk = BRepFilletAPI_MakeFillet(hole)
    seen = set()
    for e in walk(hole, TopAbs_EDGE):
        b = bounds(e)
        if b[5] - b[2] > 1.19 and b not in seen:
            seen.add(b)
            mk.Add(r, TopoDS.Edge(e))
    mk.Build()
    require(len(seen) == 4 and mk.IsDone(), "fillet")
    return mk.Shape()


def aperture(r):
    return wall_gauge(-4.82, 4.415, 4.82, 8.675, r)


def wall_clearance(gx, gy, r_window, r_shell):
    """Minimum signed support gap for parallel rounded rectangles.

    The nearest straight side limits the gap if the shell is well rounded.
    Otherwise one or both deficits are positive and the tighter corner
    is the vector sum of the two deficits. A negative result signals an
    overlap, not a Euclidean distance between disjoint bodies.
    """
    d = r_window - r_shell
    if d <= min(gx, gy):
        return min(gx, gy)
    return d - math.hypot(max(0.0, d - gx), max(0.0, d - gy))


def corner_study(case, seat, shift):
    """Which measured shell profiles could retain the uncut R1.78 opening?

    Probe ±0.02 mm either side of each analytic threshold with OCCT. Use
    gauges all the way through the wall, not the actual shell length or an
    assertion that HRO makes a circular corner of the inferred radius.
    """
    window = 1.78
    gx = 4.82 - 4.545 - shift
    gy = 8.675 - seat - shift
    require(gy <= seat - 3.36 - 4.415 + shift, "the other vertical margin is smaller")
    probes = []
    for goal in (0.0, 0.05):
        # Erode the window by goal. The larger root of the tangent-circle
        # equation lies in the quadrant containing the relevant corner.
        a, b = gx - goal, gy - goal
        require(min(a, b) > 0, "side too close for the requested margin")
        minimum = window - goal - (a + b + math.sqrt(2 * a * b))
        require(
            abs(wall_clearance(gx, gy, window, minimum) - goal) < 1e-10,
            "radius threshold",
        )
        tests = []
        for delta in (-0.02, 0.02):
            radius = minimum + delta
            tool = wall_gauge(
                -4.545 + shift, seat - 3.36 + shift, 4.545 + shift, seat + shift, radius
            )
            calc = wall_clearance(gx, gy, window, radius)
            dist = separation(tool, case)
            conflict = overlap(tool, case)
            if calc < 0:
                require(conflict > 1e-8 and dist < TOL, "expected corner clash")
            else:
                require(
                    conflict < TOL and abs(dist - calc) < TOL, "check corner distance"
                )
            require((calc > goal) == (delta > 0), "wrong side of threshold")
            tests.append(
                dict(
                    radius=radius,
                    predicted_signed_gap=calc,
                    solid_distance=dist,
                    common_mm3=conflict,
                )
            )
        probes.append(
            dict(requested_gap=goal, min_metal_corner_radius=minimum, checks=tests)
        )
    return dict(shift_xy=shift, side_margins=[gx, gy], probes=probes)


def usb(asm, dest):
    fixed, *other = read(CASE)
    require(len(other) == 7 and abs(volume(fixed) - volume(asm[0])) < TOL, "shell")
    tool = aperture(RADIUS)
    shell = boolean(BRepAlgoAPI_Cut, fixed, tool)
    removed = volume(fixed) - volume(shell)
    require(
        BRepCheck_Analyzer(shell).IsValid() and bounds(shell) == bounds(fixed), "relief"
    )
    require(
        abs(removed - (4 - math.pi) * (1.78**2 - RADIUS**2)) < TOL,
        "unexpected wall cut",
    )
    if dest:
        export(dest / "J5-window-tool-study.step", [tool])
        shell = export(dest / "BodyV6.13-J5-study.step", [shell, *other])[0]
    guard = compound(read(HRO))
    seats = []
    # Archive, report rounded seat and the limiting case on the PCB surface.
    for seat in (8.2398, 8.24, 8.275):
        original = move(guard, -1, 0, 0, 0, 0, 0, -1, seat, 0, -1, 0, 43.5)
        conflict = overlap(original, fixed)
        require(conflict > 0.15 and overlap(original, shell) < TOL, "J5 case")
        if seat == 8.2398:
            require(
                sorted(map(bounds, walk(original))) == sorted(map(bounds, asm[47:49]))
                and abs(conflict - overlap(asm[47], fixed)) < TOL,
                "J5 pose",
            )
        distance = separation(original, shell)

        # Upper of the two corners at Y=seat. The lower corner also
        # matters at lower seats. Positive is inside the aperture.
        def gap(r, d, seat=seat):
            gx = 4.82 - 4.545 - d
            gy = min(8.675 - seat, seat - 3.36 - 4.415) - d
            return wall_clearance(gx, gy, r, 0.0)

        require(
            abs(distance - gap(RADIUS, 0)) < TOL, "analytic and solid gaps disagree"
        )
        shift = move(original, 1, 0, 0, 0.1, 0, 1, 0, 0.1, 0, 0, 1, 0)
        require(
            gap(RADIUS, 0.1) > 0
            and abs(separation(shift, shell) - gap(RADIUS, 0.1)) < TOL,
            "offset guard",
        )
        # USB Type-C R2.0 figs 3-3 and 3-80. Aperture-only sharp guard.
        axis = seat - 1.68
        plug = box(-4.14, axis - 1.215, 46.4, 4.14, axis + 1.215, 47.6)
        plug_gaps = [separation(plug, s) for s in (fixed, shell)]
        require(min(plug_gaps) > 0, "plug gauge")
        # Limiting wall plane at the informative 0.05 overmold gap.
        mold = box(-6.175, axis - 3.25, 47.55, 6.175, axis + 3.25, 48.55)
        require(
            abs(min(separation(mold, item) for item in [shell, *other]) - 0.05) < TOL,
            "plug overmold",
        )
        seats.append(
            dict(
                seat_Y=seat,
                original_common_mm3=conflict,
                study_gap=distance,
                study_gap_xy_0_10=gap(RADIUS, 0.1),
                alternate_R0_90_gap_xy_0_10=gap(0.9, 0.1),
                plug_guard_gaps_original_study=plug_gaps,
                uncut_window_studies=[
                    corner_study(fixed, seat, d) for d in (0.0, 0.10)
                ],
            )
        )
    # Board dimensions read in KiCad native v, independent of seating.
    pcb = MAIN.read_text()
    require(
        all(
            a in pcb
            for a in (
                "(at 28 4 180)",
                "(at 2.89 -2.6 180)",
                "(at -2.89 -2.6 180)",
                "(at 4.32 1.05 180)",
                "(at -4.32 1.05 180)",
                "(size 0.9 1.7)",
                "(start 33.338713 1.311)",
                "(end 8.013 1.311)",
            )
        ),
        "J5 PCB datums",
    )
    return dict(
        hole_line_to_edge=4 + 2.60 - 1.311,
        edge_delta_from_HRO=4 + 2.6 - 1.311 - 5.79,
        stake_copper_to_edge=4 - 1.05 - 1.7 / 2 - 1.311,
        nominal_overhang=1.311 - (4 - 3.65),
        unchanged_window=[9.64, 4.26],
        corner_R_original_study=[1.78, RADIUS],
        removed_mm3=removed,
        seats=seats,
    )


def nearest(probe, obstacles):
    b = bounds(probe)

    def lower(i):
        q = obstacles[i][0]
        return max(
            max(x - y, u - v)
            for x, y, u, v in zip(b[:3], q[3:], q[:3], b[3:], strict=True)
        )

    d, which = math.inf, None
    for i in sorted(obstacles, key=lower):
        if lower(i) > d:
            break
        gap = separation(probe, obstacles[i][1])
        if gap < d:
            d, which = gap, i
    require(d > TOL, f"probe touches assembly #{which}")
    return dict(distance=d, solid=which)


def u_turn(x, y1, y2, w, t, insertion):
    r = (y1 - y2) * 0.5
    z0 = 30.7 - w * 0.5

    def cylinder(radius):
        return BRepPrimAPI_MakeCylinder(
            gp_Ax2(gp_Pnt(x, (y1 + y2) / 2, z0), gp_Dir(0, 0, 1)), radius, w
        ).Shape()

    ring = boolean(BRepAlgoAPI_Cut, cylinder(r + t / 2), cylinder(r - t / 2))
    turn = boolean(BRepAlgoAPI_Common, ring, box(-4, 0, 28, x, 9, 33))
    runs = [
        box(x, y - t / 2, z0, end + insertion, y + t / 2, z0 + w)
        for y, end in [(y1, 2.60), (y2, 18.1)]
    ]
    return runs + [turn]


def cable(asm, dest):
    # The two old closed body boxes are the only two solids replaced.
    targets = [(62, 2.6, 8.2398), (149, 18.1, 2.51548)]
    keep = {i: (bounds(s), s) for i, s in enumerate(asm) if i not in (62, 149)}
    require(len(keep) == 151, "assembly")
    fh = compound(read(FH))
    sockets = []
    lift = []
    gauges = []
    for i, x, seat in targets:
        socket = move(fh, 0, 1, 0, x + 1.9, 0, 0, -1, seat, -1, 0, 0, 30.7)
        require(bounds(socket) == bounds(asm[i]), "FH34 location")
        sockets.append(socket)
        # Additional space above closed body to OPEN reference + a
        # sensitivity case. No artificial clearance at the seat.
        for height in (1.75, 2.05):
            gauge = box(x, seat - height, 28.625, x + 4.1, seat - 1.1, 32.775)
            gauges.append(gauge)
            lift.append(dict(index=i, height=height, **nearest(gauge, keep)))
    y1, y2 = [s - 0.5 for _, _, s in targets]
    h = (y1 - y2) / 2
    outside = u_turn(0.6, y1, y2, 2.60, 0.33, 0)
    free = [nearest(p, keep) for p in outside]
    # Wider .33 x 2.60 guard stops at each mouth. Only a nominal
    # .30 x 2.50 end is checked inside the illustrative socket.
    seated = u_turn(0.6, y1, y2, 2.50, 0.30, 1.30)
    for gauge in gauges:
        require(
            min(separation(gauge, rail) for rail in seated) > TOL, "actuator / cable"
        )
    for socket, run in zip(sockets, seated[:2], strict=True):
        require(
            overlap(socket, run) < TOL and separation(socket, run) < TOL, "nominal tab"
        )
    length = 2 + 17.5 + math.pi * h + 2 * 1.30
    require(
        abs(sum(volume(s) for s in seated) - length * 2.50 * 0.30) < TOL,
        "developed length",
    )
    if dest:
        export(dest / "J2-J1-nominal-study.step", sockets + seated)
    concept = json.loads(CONCEPT.read_text())
    old = concept["developed_tip_to_tip_centerline_mm"]
    # Preserve the earlier concept length by moving the return tangent.
    tangent = 0.60 - (old - length) / 2
    longer = u_turn(tangent, y1, y2, 2.60, 0.33, 0)
    require(
        abs(old - 31.12472755226) < TOL
        and concept["encoder_pose_native"][:2] == [48.0, 16.8],
        "r6 routing concept",
    )
    require(abs(tangent - 0.6) < 0.02, "unexpected bend shift")
    # Second scenario. Move only the two sockets to the actual STEP PCB
    # surfaces, retaining the r6 length. This isolates the seating error.
    flat = []
    heights = []
    for (_, _, seat), board, shape in zip(targets, [147, 148], sockets, strict=True):
        surface = bounds(asm[board])[1]
        heights.append(surface - 0.50)
        socket = move(shape, 1, 0, 0, 0, 0, 1, 0, surface - seat, 0, 0, 1, 0)
        require(
            overlap(socket, asm[board]) < TOL and separation(socket, asm[board]) < TOL,
            "seating",
        )
        nearest(socket, {k: v for k, v in keep.items() if k != board})
        flat.append(socket)
    radius = (heights[0] - heights[1]) / 2
    x_flat = (2.6 + 18.1 + math.pi * radius + 2 * 1.3 - old) / 2
    require(2.6 - x_flat + 1.3 > concept["max_stiffener_mm"], "bend inside stiffener")
    flex = u_turn(x_flat, *heights, 2.50, 0.30, 1.30)
    check = u_turn(x_flat, *heights, 2.60, 0.33, 0)
    for socket, tab in zip(flat, flex[:2], strict=True):
        require(
            overlap(socket, tab) < TOL and separation(socket, tab) < TOL, "flush tab"
        )
    require(
        abs(sum(volume(a) for a in flex) - old * 2.50 * 0.30) < TOL, "retained length"
    )
    if dest:
        export(dest / "J2-J1-flush-r6-study.step", flat + flex)
    return dict(
        flush_seats=dict(
            mouth_Y=heights,
            bend_radius=radius,
            tip_to_tip=old,
            tangent_X=x_flat,
            stiffener_margin=2.6 - x_flat + 1.30 - concept["max_stiffener_mm"],
            outside_clearance=[nearest(a, keep) for a in check],
        ),
        mouth_Y=[y1, y2],
        bend_radius=h,
        tip_to_tip=length,
        stiffener_margin=2.0 + 1.30 - concept["max_stiffener_mm"],
        concept_length=old,
        concept_tangent_X=tangent,
        extended_clearance=[nearest(p, keep) for p in longer],
        outside_clearance=free,
        lift_clearance=lift,
        encoder_box_pcb_common_mm3=overlap(asm[149], asm[148]),
        encoder_tails_pcb_common_mm3=overlap(sockets[1], asm[148]),
        main_seat_to_pcb=bounds(asm[147])[1] - targets[0][2],
        encoder_seat_into_pcb=targets[1][2] - bounds(asm[148])[1],
    )


def pins():
    rows = []
    for board, ref, x in [(MAIN, "J2", 32.5), (ENC, "J1", 48)]:
        (part,) = [
            f
            for f in board.read_text().split("\n\t(footprint ")[1:]
            if f'(property "Reference" "{ref}"' in f.split("\n\t)")[0]
        ]
        require(
            f"(at {x} 16.8 -90)" in part and '(layer "F.Cu")' in part,
            "connector rotation",
        )
        pins = re.findall(
            r'\(pad "([1-4])" smd rect\s+\(at ([-.\d]+) -1\.15 270\)[^"]+\(layers [^\n]+\)\s+\(net "([^"]+)"',
            part,
        )
        mapped = [
            (int(pin), 30.7 - float(u), net.split("::")[-1]) for pin, u, net in pins
        ]
        require(
            mapped
            == [
                (1, 29.95, "GND"),
                (2, 30.45, "ENC_A_CONTACT"),
                (3, 30.95, "ENC_B_CONTACT"),
                (4, 31.45, "GND"),
            ],
            ref,
        )
        rows.append(mapped)
    require(rows[0] == rows[1], "cable pin order")
    return rows[0]


def display():
    text = FLEX.read_text(encoding="utf-8", errors="replace")
    require("如未标注公差尺寸为：%%P0.10mm" in text, "general tolerance")
    values = {}
    for entity in re.split(r"\n\s*0\s*\nDIMENSION\s*\n", text):
        record = entity.split("\n  0\n")[0].splitlines()
        fields = {
            a.strip(): b.strip()
            for a, b in zip(record[::2], record[1::2], strict=False)
        }
        if fields.get("5") in ("236EC", "236F5", "236FB", "236EE"):
            values[fields["5"]] = [round(float(fields["42"]), 4), fields["1"]]
    require(
        values
        == {
            "236EC": [9.6, ""],
            "236F5": [0.20, "<>%%P0.03"],
            "236FB": [9, "<>%%P0.05"],
            "236EE": [3.5, "<>%%P0.3"],
        },
        "flex dimensions",
    )
    return dict(
        fpc3=values,
        flex_width=[9.50, 9.70],
        recommended_F=[9.55, 9.65],
        end_thickness=[0.17, 0.23],
        flex_contact_span=[8.95, 9.05],
        recommended_C=[8.97, 9.03],
    )


def rounded(value):
    if isinstance(value, (tuple, list)):
        return [rounded(x) for x in value]
    if isinstance(value, dict):
        return {k: rounded(v) for k, v in value.items()}
    return round(value, 7) if isinstance(value, float) else value


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--export", type=Path)
    dest = args.parse_args().export
    verify_source()
    mapping = pins()
    fit = display()
    asm = read(ASSEMBLY)
    if dest:
        dest.mkdir()
    data = rounded(
        dict(J5=usb(asm, dest), J2=cable(asm, dest), J2_J1_pin_Z_net=mapping, U3=fit)
    )
    result = json.dumps(data, indent=2) + "\n"
    if dest:
        (dest / "study.json").write_text(result)
    print(result, end="")


if __name__ == "__main__":
    main()
