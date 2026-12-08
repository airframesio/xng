# Copy JAERO's aerol.cpp, printing each reassembled ISU's user data
# (benchmark instrumentation only): instrument_aerol.py <in> <out>
import sys
s = open(sys.argv[1]).read()
head = "bool ParserISU::parse(ISUItem &isuitem)\n{"
assert head in s
s = s.replace(head, head + '\n    printf("ISU\\t%06X\\t%s\\n",isuitem.AESID,isuitem.userdata.toHex().toUpper().constData());fflush(stdout);', 1)
open(sys.argv[2], "w").write("#include <cstdio>\n" + s)
