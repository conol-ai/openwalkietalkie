# Rev B connector fit studies

Use the released board, the archived assembly and the dimensions below together.
The optional case and flex files are **fit studies**. They do not replace any
release STEP, PCB, cable specification, BOM or fabrication file.

Run from `hardware/rev-b` with Python 3.13 and `cadquery-ocp-novtk==8.0.1.1.0`.

```sh
python3 -IB scripts/fh34_model.py --check
python3 -IB scripts/connector_fit.py
python3 -IB scripts/connector_fit.py --export ../new-fit-study
```

Omit the last command for a read-only run. Use a new directory for each export.
The script checks input identities and coordinates, computes boolean intersections
and distances and reimports the exported solids. All distances below are in mm.
The case frame is X = u − 28, Z = 47.5 − v, with Y normal to the board.

## J5 · HRO TYPE-C-31-M-12

The original [case](../../rev-a/mechanical-source/case/BodyV6.13.step) has a
9.64 × 4.26 opening centred on (0, 6.545), through Z = 46.5…47.5. Four R1.78
corners clip the conservative rectangular 9.09 × 3.36 connector profile.
The [HRO drawing](../../rev-a/mechanical-source/datasheets/hro-type-c-31-m-12-family-drawing.pdf#page=4)
shows rounded corners without dimensioning them. Actual interference remains
unconfirmed. A prettier nominal model cannot settle this question.

The study keeps the opening centre, width, height and wall thickness and
changes only its four radii to R0.70. It removes 2.29916 mm³. The other seven
case solids are passed through. The cutter extends 0.10 beyond each wall face.

| Seat Y | Original overlap, mm³ | R0.70 clearance | R0.70 with offset | R0.90 with offset |
| --- | ---: | ---: | ---: | ---: |
| 8.2398, archived placement | 0.160722 | 0.1993 | 0.0607 | −0.0190 |
| 8.2400, rounded report | 0.160732 | 0.1992 | 0.0606 | −0.0192 |
| 8.2750, flush to PCB | 0.164444 | 0.1798 | 0.0400 | −0.0411 |

“Offset” moves the connector 0.10 on each axis towards the tighter corner.
This is a sensitivity test. The R0.70 study uses both a solid and an analytic
check. R0.90 is an analytic comparison. No allowance for shrinkage, warpage,
coating, angular misalignment or assembly variation has been established.

The mounting holes are 5.289 from the PCB edge, 0.501 less than HRO's 5.79.
The nearest SH3/SH4 copper is 0.789 from the edge. Nominal overhang is 0.961
(PCB v = 1.311 minus face v = 0.35). Do not transfer the example boards'
adjustment to this routed board. Increasing the setback also recesses the port.

A centred, deliberately square 8.28 × 2.43 plug gauge clears the wall in both
cases. The 12.35 × 6.50 overmold box clears the exterior at the 0.05 reference
gap. See [USB Type-C Release 2.0](https://www.usb.org/sites/default/files/USB%20Type-C%20Spec%20R2.0%20-%20August%202019_0.pdf#page=46),
Figs 3-3 and 3-80 (informative mating guidance). With a 6.51 exposed shell
and a nominal recess of 0.35, a 0.05 gap leaves **6.11** available beyond the
mouth. These are wall gauges only. Verify full seating, retention, both
orientations and strain relief with the actual soldered assembly and cables.
Check corner clearance and wall strength before adopting a case revision.

### Can the existing R1.78 opening stay?

Measure the **outside of the metal receptacle**, at every section through
the wall. The shape to bound is the installed receptacle including seams
and folded edges. A section at the mating face alone does not establish
clearance through the wall. If the measured contour fits inside the stated
9.09 × 3.36 rectangle with equal circular corners, these are the required
bounding radii, rounded **up** to the next 0.001 mm.

| Seat Y | Shift on each axis | Tangency | For 0.05 wall gap |
| --- | ---: | ---: | ---: |
| 8.2398 | 0 | 0.581 | 0.704 |
| 8.2398 | 0.10 | 0.928 | 1.053 |
| 8.2750 | 0 | 0.636 | 0.759 |
| 8.2750 | 0.10 | 0.981 | 1.105 |

The 0.05 wall gap is a comparison target. The measurement uncertainty,
production clearance and installation offsets must be assessed separately.
Recompute with the measured width, height and corner positions if they
differ. A single caliper radius or a circular arc fitted only near its
midpoint cannot bound an irregular edge. Check the contour of all four
corners. Keep the original opening if actual clearance is adequate.

With parallel axes let `gx` and `gy` be the margins to the nearer straight
sides, `R` the opening radius and `r` the outer metal radius. For a target
gap `c`, shrink the opening by `c`. If either margin is smaller than `c`,
the side already fails. Otherwise put `a = gx − c`, `b = gy − c`. The
limiting corner is tangent when
`R − c − r = a + b + sqrt(2ab)`. The larger root puts the contact on
the quarter-circle. The script checks both sides of each threshold using
solid gauges at ±0.02 mm against the unmodified case. These gauge volumes
are separate from the finite-length guard intersection above.

## J2 · four-contact Hirose to encoder J1

The [r6 concept](../../rev-a/pcb-release-bodyv6.13-20260923-r6/assembly-notes/cable-concept.json)
already uses encoder u = 48.0. Main u = 32.5. Both connectors have v = 16.8,
F.Cu −90°, mouths towards −X. Their pad centres run along Z = 29.95, 30.45,
30.95, 31.45 for GND, ENC_A_CONTACT, ENC_B_CONTACT, GND. Those positions
and nets are checked on both PCBs. An untwisted return keeps the pin order.
Confirm both inner signal contacts with an unpowered continuity fixture.

[Hirose EDC3-159714-05](../../rev-a/pcb-release-bodyv6.13-20260923-r6/assembly-notes/FH34SRJ-4S-official-drawing.pdf)
sheets 1, 2 and 4 and the closed [model generator](../scripts/fh34_model.py)
supply the socket constraints. The mouth plane is assumed 0.50 above each seat.
Use 1.30 insertion per end, 2.50 × 0.30 nominal ends and a separate 2.60 × 0.33
outside guard. The guard stops at the mouths. The wider guard is never claimed
to fit inside the 2.53 nominal guide.

| Scenario | Mouth Y pair | Bend R | Tangency X | Developed tip to tip | Min. external gap |
| --- | --- | ---: | ---: | ---: | ---: |
| Archived seat, 2.0 straight | 7.7398 / 2.01548 | 2.86216 | 0.6000 | 31.09174 | 0.31952 |
| Archived seat, r6 length | same | 2.86216 | 0.58351 | 31.12473 | 0.31952 |
| Flush to both PCB faces, r6 length | 7.775 / 2.000 | 2.88750 | 0.62331 | 31.12473 | 0.33500 |

The archive puts the main seat 0.03520 above its PCB and the encoder seat
0.01548 inside its PCB. The flush variant corrects both for the study only.
It preserves the r6 length, leaves 0.477 of straight flex beyond the 2.8
maximum stiffener, and seats both nominal ends. The model uses a semicircle
and two straights. Its length is (2.6 − X) + (18.1 − X) + πR + 2 × 1.30.

The archived fit assembly has 153 solids. Two rectangular connector proxies
are replaced for this calculation. The other 151 are checked against the
outer flex guard and additional latch space above the closed 1.10 height
to 1.75 REF and to 2.05 as a sensitivity test, across 4.15 width and 4.10
depth. No collision was found in that space. The real pivot path, finger
or tool access and the absent rear cover are outside this test. Check actual
latch operation, bend rating, reinforced ends and contact face before ordering.
The alternative wheel-mounted encoder is outside this study.

## U3 · DIANWEI 8.03A5.031250

[8.03A5-C rev A](https://datasheet.lcsc.com/datasheet/pdf/1ba4fc8d02eaf13568b5f3b6fc890462.pdf?productCode=C55247264#page=2),
2024-03-01, sheet 1, PDF page 2, SHA-256
`b2208e90e9ed82571fb306671a27df07fc8bb40e3aa545095406531dedb49905`.
Read the **31P** row against the recommended FPC view. E = 10.33 is on the
underside of the connector. F is the flex width. The supplied
[FPC3 DXF](../../rev-a/mechanical-source/display/FPC3-H0175Y003MT006-1_V0.dxf)
gives unmarked dimensions a ±0.10 tolerance in note 6.

| Feature | FPC3 V0 | Recommended flex | Acceptance check |
| --- | --- | --- | --- |
| Width, 236EC | 9.50–9.70 | F 9.55–9.65 | Check both ends and lot tolerance |
| Outer contact span, 236FB | 8.95–9.05 | C 8.97–9.03 | Confirm centres optically |
| End thickness, 236F5 | 0.17–0.23 | 0.17–0.23 | Check after reinforcement |
| Reinforced length, 236EE | 3.20–3.80 | 2.75 minimum | Confirm material and the drawing's M condition |

Width and span agree nominally. Neither cable interval is wholly inside
the corresponding recommended interval. Do not use the PCB-pad tolerances
to qualify the flex. Native B.Cu 0° at (36.6, 36.75) places pin 1 at
(32.1, 38.175) and entry toward increasing v. Check contact face and full
insertion against the actual panel. The older OCN fold study uses a different
socket and pose. The logical panel name in the netlist does not identify the
receptacle or qualify this cable.
