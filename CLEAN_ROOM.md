# Clean-room policy

QuickBrick is licensed MIT OR Apache-2.0. To keep it that way, and to stay clear of other people's rights, we follow these rules.

## Rules

1. **No proprietary code.** Never read, reference or paste decompiled or disassembled code of proprietary software. This explicitly includes BrickLink Stud.io, LEGO Digital Designer, and any "source restoration" of them (for example the LDD / LegoDigitalDesigner restorations on Codeberg). If you have read such code, you must not contribute to the affected area of QuickBrick. Tell a maintainer, who will help you pick other work.

2. **Specify from public sources only.** Features are specified from public documentation, public observation of the user interface, and published file-format specifications. "I looked at what the app does" is fine. "I looked at how the app's code does it" is not.

3. **Proprietary formats.** We interoperate with proprietary file formats only through specifications that are publicly documented, or that were independently worked out from sample files. Write the findings up in `docs/formats/` before implementing anything.

4. **No proprietary data.** Never extract, copy, convert or consult data files bundled with proprietary tools: Stud.io's connectivity, collider, element and part-mapping data, its BrickLink-specific ("UnOfficial") parts, palettes, or renderer assets. Our connectivity data comes from the openly licensed LDCad Shadow Library (CC BY-SA 4.0), inference from LDraw primitives, and our own hand-written overrides. Parts come from the official LDraw library only.

5. **GPL code.** Code under the GPL (LeoCAD, for example) may be read for ideas, but never copied, translated or closely paraphrased. QuickBrick is MIT/Apache-2.0 and cannot take GPL code.

6. **AI-assisted work.** AI-assisted contributions follow the same rules. Do not paste proprietary or decompiled code into an assistant, and do not accept output you suspect was derived from it. You are responsible for what you submit.

7. **Pull requests.** Every pull request must tick the clean-room checkbox in the template. If you are unsure, say so in the PR and a maintainer will add the `clean-room-review` label.

## What is fine

- Using the LDraw parts library and the LDraw file format specification.
- Using public help articles, manuals and release notes of other tools to describe a feature.
- Using permissively licensed (MIT, Apache-2.0, BSD) code with correct attribution, if the license is compatible.
- Studying published file samples to document a format.

## If something slips through

Report it to the maintainers (see `SECURITY.md` for private reporting). We will remove the affected material and, if needed, rewrite it from a clean specification.
