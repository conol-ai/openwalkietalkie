# Component-model provenance

The STEP models are provided as part of this PCB design, for assembly-fit work.
`manifest.json` identifies each model's MPN, bounds, source/evidence, geometry
type and SHA-256. `registered-model-provenance.json` records the rigid datum
transforms for the switch and encoder assets already supplied with the project.

- Molex 53261-0271 (J1) and 53261-0371 (J3, new in Rev B): KiCad packages3D models by Rene Poeschl, copyright 2018.
  Their original STEP headers retain the CC BY-SA 4.0 notice and KiCad design
  exception. See the [KiCad library license](https://github.com/KiCad/kicad-packages3D/blob/master/LICENSE.md).
- PTS636: registered KiCad community Sx25 model from the project's existing
  mechanical assets. This is not manufacturer-authored CAD. A 0.05 mm seating
  correction is recorded in the provenance report.
- SKTDLDE010 and EC05E1220401: registered copies of the existing project
  manufacturer STEP assets. Original shapes are retained, with only rigid
  seating-frame transforms.
- Other models are generated dimensional envelopes, not vendor STEP files.
  Their datasheet and package evidence is recorded in the manifest.

The USB model deliberately does not invent the undimensioned rounded mouth
profile. The fit implications are described in the main README.

## J2 encoder cable socket

The [generator](../scripts/fh34_model.py) uses Hirose's
[EDC3-159714-05](../../rev-a/pcb-release-bodyv6.13-20260923-r6/assembly-notes/FH34SRJ-4S-official-drawing.pdf)
for [FH34SRJ-4S-0.5SH(99)](https://www.hirose.com/en/product/p/CL0580-1238-7-99).
The geometry is original. No Hirose CAD is included.

- Sheets 1 and 4 give the four-way row. The body is 4.00 × 3.80 mm
  nominal in plan. The closed model uses the upper height limit of
  1.10 mm. Section Q shows the lever open at 1.75 mm reference height.
- In the land frame, contact 1 is at X = +0.75 mm and the pitch is
  0.50 mm. The opening faces +Y (−Y in STEP). After J2's −90° turn,
  the cable approaches from the left of the main board. The hold-downs
  sit 3.38 mm apart on lands with centres 3.50 mm apart.
- Sheets 1, 2 and 4 give a nominal 2.50 × 0.30 mm cable, a 2.53 mm
  mouth, 1.30 mm insertion and a 0.35 mm bottom datum. The contact
  station lies 0.85 mm from the stop. The script checks that the
  nominal blade fits between the opposing contact faces.
- The internal shapes, lock ribs, index mark, contact profiles and
  colours are illustrative. The model does not simulate spring
  deflection, latch travel, tool access or the flex bend.

From `hardware/rev-b`, with Python 3.13 and
`cadquery-ocp-novtk==8.0.1.1.0` installed, run the following commands.

```sh
python3 -I scripts/fh34_model.py --check
kicad-cli pcb export step --subst-models -o /tmp/main-revb-with-j2.step main/main-revb.kicad_pcb
```

Use `--output /tmp/j2.step` instead of `--check` for a standalone STEP.
The release snapshots in `3d/` still use the original filled volume.
The Rev A encoder assets and the Rev B board, pads, BOM and placement
files are unchanged.
