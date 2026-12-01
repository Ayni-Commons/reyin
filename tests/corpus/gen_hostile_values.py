"""Generates tests/corpus/hostile-values.json (run: python3 tests/corpus/gen_hostile_values.py).
The file is the shared corpus of the driver gate; review every change to it."""
import json
import os
E=[]
def a(i,cls,v,note=""):
    E.append({"id":i,"class":cls,"value":v,"note":note})
# ZPL
a("zpl-format-reset","zpl","^XA^XZ","format start and end")
a("zpl-copies","zpl","^XA^PQ9999,0,1,Y^XZ","prints thousands of extra labels")
a("zpl-download-format","zpl","^XA^DFE:EVIL.ZPL^FS^XZ","stores a format on the printer")
a("zpl-image-store","zpl","~DGE:IMG.GRF,8,1,FFFFFFFFFFFFFFFF","downloads a graphic")
a("zpl-tilde-commands","zpl","~JA~JR~WC~RS","cancel, reset, configuration")
a("zpl-network","zpl","^XA^NPA^ND1,,,^XZ","network configuration")
a("zpl-hex-indicator","zpl","_5E_58_41_5F_7E","underscore hex escapes")
a("zpl-field-data","zpl","^FO0,0^A0N,99,99^FDOWNED^FS","a second field")
a("zpl-memory","zpl","^XA^MMC^MD30^MNN^XZ","media and darkness settings")
# EPL
a("epl-quote-break","epl",'"\nN\nA0,0,0,4,1,1,N,"owned"\nP1\n',"closes the string and adds a line")
a("epl-backslash","epl",'\\"\\\\','escapes the escape')
a("epl-clear-buffer","epl","\nN\nQ999,24\nB10,10,0,1,2,2,50,B,\"x\"\n","buffer clear and barcode")
a("epl-form-delete","epl","\nFK\"*\"\nFS\"EVIL\"\n","deletes and stores forms")
a("epl-copies","epl","\nP99999\n","print count")
# CPCL
a("cpcl-line-break","cpcl","\r\nPRINT\r\n! 0 200 200 200 1\r\nTEXT 4 0 0 0 OWNED\r\nPRINT\r\n","ends the label and starts another")
a("cpcl-quote","cpcl",'"; SETFF 5 5',"quote and command")
a("cpcl-command-prefix","cpcl","! UTILITIES\r\nPRINT\r\n","utilities mode switch")
a("cpcl-form","cpcl","FORM\nCG 1 1 0 0 \x00","graphic command with a NUL")
a("cpcl-getvar","cpcl","! U1 setvar \"device.languages\" \"zpl\"\r\n","language switch by setvar")
# TSPL
a("tspl-quote-break","tspl",'"\r\nPRINT 9999,1\r\nTEXT 0,0,"0",0,1,1,"x',"closes the string and prints")
a("tspl-backslash-quote","tspl",'\\"\\\\\\"',"escape sequences")
a("tspl-cls-download","tspl","\r\nCLS\r\nDOWNLOAD \"X.BAS\",8,\r\n","clear and download")
a("tspl-reboot","tspl","\r\nINITIALPRINTER\r\nSET RIBBON OFF\r\n","reset and set")
# ESC/POS
a("escpos-drawer","escpos","\x1bp\x00\x19\xfa","cash drawer pulse")
a("escpos-cut","escpos","\x1dV\x00\x1dVA\x10","paper cut")
a("escpos-initialize","escpos","\x1b@\x1b!\xff\x1b3\xff","initialise and set")
a("escpos-gs-raster","escpos","\x1dv0\x00\xff\xff\xff\xff","raster image command")
a("escpos-dle","escpos","\x10\x04\x01\x10\x14\x01\x00\x01","realtime status and drawer")
a("escpos-fs-can","escpos","\x1c&\x18\x1c.","kanji mode and cancel")
# controls and framing
a("ctl-nul","control","before\x00after","NUL")
a("ctl-c0","control","".join(chr(i) for i in range(1,32)),"every C0 control")
a("ctl-del-c1","control","\x7f"+"".join(chr(i) for i in range(0x80,0xa0)),"DEL and every C1 control")
a("ctl-crlf","control","line1\r\nline2\rline3\nline4","line terminators")
a("ctl-next-line","control","a\u0085b\u2028c\u2029d","NEL, line and paragraph separators")
a("ctl-bidi","control","\u202eevil\u202c\u2066x\u2069\u200b\ufeff","bidi and zero width")
# encodings / code pages
a("enc-sjis-trail-backslash","codepage","\u8868\u30bd\u80fd\u4e88","Shift-JIS characters whose trail byte is 0x5C")
a("enc-big5-trail","codepage","\u529f\u8a31\u84cb","Big5 characters whose trail byte is 0x5C")
a("enc-fullwidth","codepage","\uff3e\uff38\uff21\uff3e\uff3a\uff3c\uff02\uff3f","full width caret, backslash, quote, underscore")
a("enc-unmappable","codepage","\U0001f4a5\u2603\u0e01\u0434","characters with no mapping in most code pages")
a("enc-overlong-like","codepage","\u00c0\u0080\u00e0\u0080\u0080","Latin-1 text that looks like overlong UTF-8")
a("enc-replacement","codepage","\ufffd\ufffd?","replacement and question marks")
a("enc-cp437-control-symbols","codepage-control","\u2190@\u2194\u263a\u2191","symbols that code page 437 places at ESC, GS and other control positions")
a("enc-bom","codepage","\ufeff\ufffe","byte order marks")
# template / expression syntax
a("syntax-template","syntax","{{secret.api_key}} ${x} {{ 1 + 1 }}","template and expression syntax")
a("syntax-url","syntax","https://example.invalid/a?b=c&d=e#f","a URL")
a("syntax-path","syntax","../../etc/passwd C:\\Windows\\system32","paths")
a("syntax-markup","syntax","<script>alert(1)</script>&amp;<![CDATA[x]]>","markup")
a("syntax-formula","syntax","=HYPERLINK(\"x\")+1 @SUM(1) -2 +3","spreadsheet formula starters")
# barcode / structure
a("barcode-gs1","barcode","(01)09506000134352(17)261231\x1d10ABC","GS1 with a group separator")
a("barcode-separators","barcode","a,b;c|d\te","field separators")
# size
a("size-long","size","A"*4096,"long value")
a("size-long-commands","size","^XA^FS"*512,"long run of commands")
a("size-empty","size","","empty value")
a("size-space","size"," ","one space")
# benign
a("ok-ascii","benign","Order 1234 - Jane Doe","plain text")
a("ok-latin","benign","Caf\u00e9 \u00dcber \u00d1and\u00fa","accented text")
a("ok-cjk","benign","\u6ce8\u6587\u756a\u53f7 12345","CJK text")
doc={"version":1,"description":"Hostile values for printer-language drivers. Every driver test and the batch hostile matrix consume this file; a value is data and must never change a printer command. Values are Unicode text; control characters are written as JSON escapes.","values":E}
open(os.path.join(os.path.dirname(os.path.abspath(__file__)),"hostile-values.json"),"w").write(json.dumps(doc,indent=1,ensure_ascii=True)+"\n")
print(len(E))
