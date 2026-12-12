// Comparison harness: runs OpenITC's native decoder (its itc.cpp, unchanged)
// over a cf32 baseband file at 96 kS/s, the way its `demod -f` command does,
// and prints each distinct CRC-good packet once.
#include <cstdio>
#include <fstream>
#include <set>
#include <string>
#include "itc.h"
using namespace openitc;
int main(int argc, char** argv) {
    std::ifstream in(argv[1], std::ios::binary);
    int max_errors = argc > 2 ? atoi(argv[2]) : 8;
    int sps = argc > 3 ? atoi(argv[3]) : 12;  // 12 = half rate, 6 = full rate
    std::vector<cf> y; float b[2];
    while (in.read((char*)b, 8)) y.push_back(cf(b[0], b[1]));
    std::set<std::string> seen; int headers = 0;
    std::set<size_t> hdrpos;
    for (int o = 0; o < sps; ++o) {
        std::vector<uint8_t> bits;
        pi4dqpsk_demod(y, sps, o, bits);
        for (auto h : find_sync(bits, max_errors)) {
            auto bytes = pack_bits_msb(bits, h.bit_pos, 64 + 48 + 256 * 8);
            if (bytes.size() < 14) continue;
            ItcHeader hdr;
            if (!decode_header(&bytes[8], hdr)) continue;
            if (hdrpos.insert(h.bit_pos / 16).second) ++headers;
            ItcPacket pkt;
            if (decode_packet(bytes, pkt) && pkt.valid) {
                std::string s; char t[4];
                snprintf(t, 4, "%02x", pkt.type); s += t; s += " ";
                for (auto v : pkt.payload) { snprintf(t, 4, "%02x", v); s += t; }
                seen.insert(s);
            }
        }
    }
    for (auto& s : seen) printf("%s\n", s.c_str());
    fprintf(stderr, "headers (approx distinct) %d, distinct CRC-good packets %zu\n", headers, seen.size());
}
