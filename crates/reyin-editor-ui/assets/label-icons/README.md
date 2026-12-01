# Printable label icons

PNG derivatives of the pinned source paths in `../../public/label-icon-licenses.txt`. Strip the library prefix from each PNG filename to find the original SVG. Render with `rsvg-convert --background-color white --width 256 --height 256`. The original curated icons remain available at the front of the library.


## Complete Lucide catalog

The packed catalog contains all 2,151 canonical SVG files from Lucide
`44bfe3f3ba0ec3667e1d282aa639e9f1c9bfb975`. Each entry is a 128px PNG with its
upstream categories and search terms. The binary contains concatenated PNGs.
The TSV contains their slugs, labels, categories, terms, offsets and lengths.

Download the pinned Lucide source archive and extract it. Run
`python3 scripts/import-lucide-label-icons.py /path/to/lucide-44bfe3f3ba0ec3667e1d282aa639e9f1c9bfb975`
from the repository root with librsvg 2.63.4. The source license notice appears
in the editor and in `../../public/label-icon-licenses.txt`.
