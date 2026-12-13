# SPDX-License-Identifier: MIT
"""Build or check the closed Rev B J2 envelope from EDC3-159714-05.

Python 3.13 with cadquery-ocp-novtk==8.0.1.1.0. No network or vendor CAD.
Use --check for the committed model, or --output FILE for a separate copy.
The generated hardware model is part of Rev B under CERN-OHL-P-2.0.
"""
import argparse
import hashlib
import json
import re
import tempfile
from pathlib import Path

from OCP.Bnd import Bnd_Box
from OCP.BRep import BRep_Builder
from OCP.BRepAlgoAPI import BRepAlgoAPI_Common
from OCP.BRepBndLib import BRepBndLib
from OCP.BRepBuilderAPI import BRepBuilderAPI_MakeFace, BRepBuilderAPI_MakePolygon
from OCP.BRepCheck import BRepCheck_Analyzer
from OCP.BRepGProp import BRepGProp
from OCP.BRepPrimAPI import BRepPrimAPI_MakeBox, BRepPrimAPI_MakePrism
from OCP.GProp import GProp_GProps
from OCP.IFSelect import IFSelect_RetDone
from OCP.Quantity import Quantity_Color, Quantity_TOC_sRGB
from OCP.STEPCAFControl import STEPCAFControl_Writer
from OCP.STEPControl import STEPControl_AsIs, STEPControl_Reader
from OCP.TCollection import TCollection_ExtendedString
from OCP.TDataStd import TDataStd_Name
from OCP.TDocStd import TDocStd_Document
from OCP.TopAbs import TopAbs_SOLID
from OCP.TopExp import TopExp_Explorer
from OCP.XCAFDoc import XCAFDoc_DocumentTool, XCAFDoc_ColorGen
from OCP.TopoDS import TopoDS_Compound
from OCP.gp import gp_Pnt, gp_Vec

ROOT = Path(__file__).resolve().parents[1]
NAME = "FH34SRJ-4S-0.5SH_99_"
PDF = (ROOT.parent / "rev-a/pcb-release-bodyv6.13-20260923-r6/assembly-notes"
       / "FH34SRJ-4S-official-drawing.pdf")
PDF_HASH = "6fd044bb208541c3bf0da98bba194fe31acc8194b4a35679bd02946a73713c71"
COLOURS = {"LCP": (0.63, 0.64, 0.63), "PA": (0.13, 0.14, 0.16),
           "tin": (0.83, 0.85, 0.87), "gold": (0.94, 0.70, 0.31)}


# Work in land coordinates, pin 1 at +X and the mouth at +Y. Reflect
# Y once on export to the local, right-handed KiCad STEP frame.
def box(x, y, z):
    return BRepPrimAPI_MakeBox(gp_Pnt(x[0], -y[1], z[0]), gp_Pnt(x[1], -y[0], z[1])).Shape()


def section(span, yz):
    wire = BRepBuilderAPI_MakePolygon()
    for y, z in yz:
        wire.Add(gp_Pnt(span[0], -y, z))
    wire.Close()
    face = BRepBuilderAPI_MakeFace(wire.Wire()).Face()
    return BRepPrimAPI_MakePrism(face, gp_Vec(span[1] - span[0], 0, 0)).Shape()


def parts():
    # Sheets 1 and 4. A = 4, B = 1.5, C = 2.53, D = 3.38 mm.
    # Local Y = 1.90 at the mouth, -1.00 at the back of the 2.9 housing.
    # Use the upper limit for closed height. The 1.75 REF is the OPEN view.
    # Wall cuts and latch, rib and contact profiles are illustrative.
    sides = (-2, 2)
    inner = (-1.265, 1.265)
    yield "LCP", "Rear base", box(sides, (-1, .60), (.12, .38))
    yield "LCP", "Cable stop", box(sides, (-.05, .60), (.38, 1.1))
    yield "LCP", "Lower guide", section(inner, [(.60, .05), (1.77, .05), (1.9, .14),
                                                (1.9, .18), (.60, .18)])
    yield "LCP", "Upper guide", section(inner, [(.60, .82), (1.80, .82), (1.90, .94),
                                                (1.90, 1.06), (1.86, 1.10), (.60, 1.10)])

    # Rear flip lock, in the dashed (closed) position in section Q.
    yield "PA", "Actuator", section((-1.84, 1.84),
                                     [(-.05, .39), (-1.64, .39), (-1.64, .55),
                                      (-1.9, .69), (-1.9, .94), (-1.84, 1.00), (-.05, 1.00)])
    for n, y in enumerate((-1.71, -1.42)):
        yield "PA", f"Grip {n + 1}", section((-1.61, 1.61),
                                             [(y, 1.), (y + .13, 1.), (y + .10, 1.07), (y + .03, 1.07)])
    for sign, end in ((-1, "left"), (1, "right")):
        def interval(lo, hi):
            return sorted((sign * lo, sign * hi))

        yield "LCP", f"Hinge {end}", box(interval(1.84, 2.), (-1., -.05), (.38, 1.08))
        yield "LCP", f"Guide {end}", section(interval(1.265, 1.59),
                                               [(.6, .05), (1.81, .05), (1.9, .14),
                                                (1.9, 1.01), (1.81, 1.10), (.6, 1.10)])
        yield "LCP", f"Shoulder {end}", section(interval(1.59, 2.),
                                                  [(.60, .05), (.94, .05), (.94, .30),
                                                   (1.82, .30), (1.82, .97), (1.69, 1.10), (.6, 1.10)])
        # D locates the tabs inside the MP lands. The .065 and .185
        # offsets on sheet 1 distinguish their centres from the pads'.
        yield "tin", f"Hold-down {end}", section(interval(1.615, 1.765),
                                                   [(1.1, 0), (1.6, 0), (1.68, .10),
                                                    (1.68, .30), (1.10, .30)])

    for pin, x in enumerate((.75, .25, -.25, -.75), 1):
        lead = (x - .075, x + .075)
        # Tail length .38, protrusion .30. Top and bottom fingers touch
        # the two faces of the nominal .30 cable, .85 from its end stop.
        yield "tin", f"Pin {pin}", section(lead, [(-1.30, 0), (-.92, 0), (-.92, .12),
                                                  (-1., .12), (-1., .29), (-1.23, .29),
                                                  (-1.23, .11), (-1.30, .11)])
        lower = [(.6, .18), (1.70, .18), (1.70, .22), (1.48, .35), (1.42, .35), (1.26, .27), (.60, .27)]
        yield "gold", f"Lower spring {pin}", section(lead, lower)
        yield "gold", f"Upper spring {pin}", section(lead, [(u, 1. - z) for u, z in lower])
        yield "tin", f"Cam {pin}", section(lead, [(-.78, 1.), (-.25, 1.), (-.25, 1.04),
                                                   (-.31, 1.08), (-.73, 1.08), (-.78, 1.04)])

    # A raised index at the pin-1 end. Do not reproduce the maker's logo.
    wire = BRepBuilderAPI_MakePolygon()
    for x, y in ((.61, -.91), (.89, -.91), (.75, -1.17)):
        wire.Add(gp_Pnt(x, -y, 1.0))
    wire.Close()
    face = BRepBuilderAPI_MakeFace(wire.Wire()).Face()
    yield "PA", "Pin 1 mark", BRepPrimAPI_MakePrism(face, gp_Vec(0, 0, .07)).Shape()


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def export(path):
    doc = TDocStd_Document(TCollection_ExtendedString("MDTV-XCAF"))
    shapes = XCAFDoc_DocumentTool.ShapeTool_s(doc.Main())
    colours = XCAFDoc_DocumentTool.ColorTool_s(doc.Main())
    items = list(parts())
    assembly = TopoDS_Compound()
    builder = BRep_Builder()
    builder.MakeCompound(assembly)
    for _, _, part in items:
        builder.Add(assembly, part)
    root = shapes.AddShape(assembly, False)
    TDataStd_Name.Set_s(root, TCollection_ExtendedString(NAME))
    for material, name, part in items:
        label = shapes.AddSubShape(root, part)
        TDataStd_Name.Set_s(label, TCollection_ExtendedString(name))
        colour = Quantity_Color(*COLOURS[material], Quantity_TOC_sRGB)
        colours.SetColor(label, colour, XCAFDoc_ColorGen)

    writer = STEPCAFControl_Writer()
    if not writer.Transfer(doc, STEPControl_AsIs) or writer.Write(str(path)) != IFSelect_RetDone:
        raise ValueError("STEP export failed")
    # Use the model revision date and strip OCCT line-end padding.
    raw = path.read_bytes()
    header = (b"FILE_NAME('FH34SRJ-4S-0.5SH_99_.step','2026-12-13T00:00:00',"
              b"('OpenWalkieTalkie'),('OpenWalkieTalkie'),'Open CASCADE','fh34_model.py','');")
    raw, matches = re.subn(rb"FILE_NAME\(.*?\);", header, raw, count=1, flags=re.S)
    if matches != 1:
        raise ValueError("STEP header missing")
    path.write_bytes(b"\n".join(line.rstrip() for line in raw.splitlines()) + b"\n")
    return len(items)


def volume(shape):
    properties = GProp_GProps()
    BRepGProp.VolumeProperties_s(shape, properties)
    return properties.Mass()


def verify(path, count, bounds):
    reader = STEPControl_Reader()
    if reader.ReadFile(str(path)) != IFSelect_RetDone or not reader.TransferRoots():
        raise ValueError("STEP import failed")
    shape = reader.OneShape()
    if not BRepCheck_Analyzer(shape, True).IsValid():
        raise ValueError("invalid STEP shape")
    bb = Bnd_Box()
    BRepBndLib.AddOptimal_s(shape, bb, False, False)
    actual = [[round(x, 6) for x in p.Coord()] for p in (bb.CornerMin(), bb.CornerMax())]
    if actual != bounds:
        raise ValueError(f"expected {bounds}, got {actual}")
    # Page 2, G = 2.50. Section Q, 1.30 insertion and .35 nominal underside.
    cable = box((-1.25, 1.25), (.60, 2.5), (.35, .65))
    overlap = BRepAlgoAPI_Common(shape, cable)
    if not overlap.IsDone() or abs(volume(overlap.Shape())) > 1e-8:
        raise ValueError("nominal cable path obstructed")
    explorer = TopExp_Explorer(shape, TopAbs_SOLID)
    actual_count = 0
    while explorer.More():
        if volume(explorer.Current()) <= 0:
            raise ValueError("non-positive solid volume")
        actual_count += 1
        explorer.Next()
    if actual_count != count:
        raise ValueError(f"expected {count} solids, got {actual_count}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--check", action="store_true")
    action.add_argument("--output", type=Path)
    args = parser.parse_args()
    if sha(PDF) != PDF_HASH:
        raise SystemExit("unexpected Hirose drawing, recheck dimensions")
    manifest = json.loads((ROOT / "models/manifest.json").read_text())
    record = manifest["models"][NAME]
    if manifest["reference_models"]["main"]["J2"] != NAME:
        raise SystemExit("J2 model reference changed")
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / record["file"]
        count = export(path)
        verify(path, count, record["bounds_mm"])
        if args.check:
            shipped = ROOT / "models" / record["file"]
            if sha(shipped) != record["sha256"] or shipped.read_bytes() != path.read_bytes():
                raise SystemExit("J2 model or manifest is stale")
        else:
            args.output.write_bytes(path.read_bytes())
        print(f"J2  {count} solids  {sha(path)}")


if __name__ == "__main__":
    main()
