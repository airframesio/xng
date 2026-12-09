# Copy JAERO's aerol.cpp, printing each reassembled ISU's user data
# (benchmark instrumentation only): instrument_aerol.py <in> <out>
import sys
s = open(sys.argv[1]).read()
head = "bool ParserISU::parse(ISUItem &isuitem)\n{"
assert head in s
s = s.replace(head, head + '\n    printf("ISU\\t%06X\\t%s\\n",isuitem.AESID,isuitem.userdata.toHex().toUpper().constData());fflush(stdout);', 1)
# C-band bursts: one line per CRC-good R packet (17 info bytes) and T packet.
r = "                case RTChannelDeleaveFECScram::OK_R_Packet:\n                {\n"
assert r in s
s = s.replace(r, r + '                    printf("RPKT\\t%s\\n",rtchanneldeleavefecscram.infofield.left(17).toHex().toUpper().constData());fflush(stdout);\n', 1)
t = "                case RTChannelDeleaveFECScram::OK_T_Packet:\n                {\n"
assert t in s
s = s.replace(t, t + '                    printf("TPKT\\t%s\\t%d\\n",rtchanneldeleavefecscram.infofield.left(4).toHex().toUpper().constData(),rtchanneldeleavefecscram.numberofsus);fflush(stdout);\n', 1)
open(sys.argv[2], "w").write("#include <cstdio>\n" + s)
