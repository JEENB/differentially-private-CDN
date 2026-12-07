#pragma once
#include <cstddef>
#include <array>

namespace DatabaseConstants {
  #ifndef ONION_PIR_MAX_FST_DIM_SZ
  #define ONION_PIR_MAX_FST_DIM_SZ 256
  #endif

  #ifndef ONION_PIR_POLY_DEGREE
  #define ONION_PIR_POLY_DEGREE 4096
  #endif

  #ifndef ONION_PIR_NUM_ENTRIES
  #define ONION_PIR_NUM_ENTRIES 3500
  #endif

  #ifndef ONION_PIR_ENTRY_SIZE
  #define ONION_PIR_ENTRY_SIZE 0
  #endif

  #ifndef ONION_PIR_GSW_L
  #define ONION_PIR_GSW_L 4
  #endif

  #ifndef ONION_PIR_GSW_L_KEY
  #define ONION_PIR_GSW_L_KEY 8
  #endif

  #ifndef ONION_PIR_PLAIN_MOD
  #define ONION_PIR_PLAIN_MOD 46
  #endif

  #ifndef ONION_PIR_SMALL_Q_WIDTH
  #define ONION_PIR_SMALL_Q_WIDTH 57
  #endif

  // Currently, if the degree is 4096, 256 for the first dimension looks optimal. 
  // If the degree is 2048, 512 for the first dimension looks optimal.

  // ============================================================================================
  // ! THE FOLLOWING FEW CHOICES ARE FOR POLYNOMIAL DEGREE = 4096
  // ============================================================================================

  // ! ========================== 2^19 * 24KB = 12GB (best throughput) ==========================
  // constexpr size_t MaxFstDimSz = 512;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 1 << 19;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;                   // 46 bits used for user data
  // constexpr size_t SmallQWidth = 57;                // modulus switching width.
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q

  // ! ========================== 2^18 * 24KB = 6GB  ==========================
  // constexpr size_t MaxFstDimSz = 256;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 1 << 18;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q


  // ! ========================== 2^18 * 4/3 * 24KB = 8208MB ==========================
  // constexpr size_t MaxFstDimSz = 256;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = (1 << 18) * 4/3;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr size_t SmallQWidth = 57;                // modulus switching width.
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q


  // ! ========================== 2^16 * 24KB = 1.5GB (normal test) ==========================
  // constexpr size_t MaxFstDimSz = 512;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 1 << 16;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr size_t SmallQWidth = 57;                // modulus switching width.
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q

  // ! ========================== 2^16 / 1.5 * 24KB = 1026MB ==========================
  // constexpr size_t MaxFstDimSz = 256;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = (1 << 16)/1.5;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr size_t SmallQWidth = 57;                // modulus switching width.
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q

  // ! ========================== 2^15 * 24KB = 768MB ==========================
  // constexpr size_t MaxFstDimSz = 256;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 1 << 15;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q


  // ! ========================== 2^14 * 24KB = 384MB ==========================
  // constexpr size_t MaxFstDimSz = 256;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 1 << 14;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr size_t SmallQWidth = 57;                // modulus switching width.
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q

  // ! ========================== 256.5MB (n=4096) ==========================
  // constexpr size_t MaxFstDimSz = 256;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 10944;              // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr size_t SmallQWidth = 57;                // modulus switching width.
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q

  // ! ========================== 2^13 * 24KB = 192MB ==========================
  // constexpr size_t MaxFstDimSz = 256;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 1 << 13;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q

  // ! ========================== 2^10 * 24KB = 24MB (quick test) ==========================
  // constexpr size_t MaxFstDimSz = 256;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 1 << 10;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 5;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 10;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q


// ! ========================== 2^8 * 24KB = 6MB (first dimension size test) ==========================
  // constexpr size_t MaxFstDimSz = 256;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = MaxFstDimSz;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 10;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 30;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q


  // ! ========================== 2^23 * 1KB = 8GB (general large test case when n = 4096) ==========================
  // constexpr size_t MaxFstDimSz = 256;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 1 << 23;            // number of entries in the database. Will be padded to multiples of other dimension size.
  // constexpr size_t EntrySize = 1024;                // 1KB
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q

  // ! ========================== 2^20 * 1KB = 1GB (general normal test case when n = 4096) ==========================
  // constexpr size_t MaxFstDimSz = 256;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 1 << 20;            // number of entries in the database. Will be padded to multiples of other dimension size.
  // constexpr size_t EntrySize = 1024;                // 1KB
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q

  // ! ========================== 2^19 * 1KB = 512MB (general small test case when n = 4096) ==========================
  // constexpr size_t MaxFstDimSz = 256;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 1 << 19;            // number of entries in the database. Will be padded to multiples of other dimension size.
  // constexpr size_t EntrySize = 1024;                // 1KB
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q

  // ! ========================== 2^10 * 1KB = 1MB (general tiny test case when n = 4096) ==========================
  // constexpr size_t MaxFstDimSz = 256;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 1 << 10;            // number of entries in the database. Will be padded to multiples of other dimension size.
  // constexpr size_t EntrySize = 1024;                // 1KB
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q

  // ============================================================================================
  // ! THE FOLLOWING FEW CHOICES ARE FOR POLYNOMIAL DEGREE = 2048
  // ============================================================================================

  // ! ========================== 2^21 * 4KB = 8GB (best throughput) ==========================
  // constexpr size_t MaxFstDimSz = 512;                  // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 2048;
  // constexpr size_t NumEntries = 1 << 21;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 5;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 10;                   // GSW for query expansion
  // constexpr size_t PlainMod = 16;
  // constexpr size_t SmallQWidth = 27;    // modulus switching width
  // constexpr std::array<size_t, 2> CoeffMods = {60, 60}; // log q = 60.

  // ! ========================== 2^18 * 4KB = 1GB ==========================
  // constexpr size_t MaxFstDimSz = 512;                 // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 2048;
  // constexpr size_t NumEntries = 1 << 18;              // number of entries in the database
  // constexpr size_t EntrySize = 0;                     // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 5;                         // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 10;                    // GSW for query expansion
  // constexpr size_t PlainMod = 16;
  // constexpr size_t SmallQWidth = 27;                  // modulus switching width
  // constexpr std::array<size_t, 2> CoeffMods = {60, 60}; // log q = 60.


  // ! ========================== 2^17 * 4KB = 512MB ==========================
  // constexpr size_t MaxFstDimSz = 512;                  // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 2048;
  // constexpr size_t NumEntries = 1 << 17;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 5;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 10;                   // GSW for query expansion
  // constexpr size_t PlainMod = 16;
  // constexpr size_t SmallQWidth = 27;  // modulus switching width
  // constexpr std::array<size_t, 2> CoeffMods = {60, 60}; // log q = 60.



  // ! ========================== Small test config: 2^10 entries, max entry size (EntrySize = 0) ==========================
  // This keeps the polynomial degree and moduli identical to the large setting,
  // but greatly reduces the logical database size so experiments can run in
  // constrained environments while still using "max object size" semantics
  // (one entry per plaintext).
  constexpr size_t MaxFstDimSz = ONION_PIR_MAX_FST_DIM_SZ;
  constexpr size_t PolyDegree = ONION_PIR_POLY_DEGREE;
  constexpr size_t NumEntries = ONION_PIR_NUM_ENTRIES;
  constexpr size_t EntrySize = ONION_PIR_ENTRY_SIZE;          // auto: max entry size (one per plaintext)
  constexpr size_t GSW_L = ONION_PIR_GSW_L;
  constexpr size_t GSW_L_KEY = ONION_PIR_GSW_L_KEY;
  constexpr size_t PlainMod = ONION_PIR_PLAIN_MOD;
  constexpr size_t SmallQWidth = ONION_PIR_SMALL_Q_WIDTH;
  constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 };

  // ! ========================== 2^23 * 1KB = 8GB (general test case when n = 2048) ==========================
  // constexpr size_t MaxFstDimSz = 512;                  // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 2048;
  // constexpr size_t NumEntries = 1 << 23;            // number of entries in the database. Will be padded to multiples of other dimension size.
    // constexpr size_t EntrySize = 1024;                // 1KB
    // constexpr size_t GSW_L = 5;                       // parameter for GSW scheme
    // constexpr size_t GSW_L_KEY = 10;                   // GSW for query expansion
    // constexpr size_t PlainMod = 16;
    // constexpr std::array<size_t, 2> CoeffMods = {60, 60}; // log q = 60.

  // ! ========================== 2^20 * 1KB = 1GB (general test case when n = 2048) ==========================
  // constexpr size_t MaxFstDimSz = 512;                  // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 2048;
  // constexpr size_t NumEntries = 1 << 20;            // number of entries in the database. Will be padded to multiples of other dimension size.
  // constexpr size_t EntrySize = 1024;                // 1KB
  // constexpr size_t GSW_L = 5;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 10;                   // GSW for query expansion
  // constexpr size_t PlainMod = 16;
  // constexpr std::array<size_t, 2> CoeffMods = {60, 60}; // log q = 60.

  // ! ========================== 2^22 * 256B = 1GB (general test case when n = 2048) ==========================
  // constexpr size_t MaxFstDimSz = 512;                  // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 2048;
  // constexpr size_t NumEntries = 1 << 22;             // number of entries in the database. Will be padded to multiples of other dimension size.
  // constexpr size_t EntrySize = 256;                  // 256B
  // constexpr size_t GSW_L = 5;                        // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 10;                   // GSW for query expansion
  // constexpr size_t PlainMod = 16;
  // constexpr std::array<size_t, 2> CoeffMods = {60, 60}; // log q = 60.


  // ! ========================== 2^21 * 256B = 512MB (general small test case when n = 2048) ==========================
  // constexpr size_t MaxFstDimSz = 512;                  // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 2048;
  // constexpr size_t NumEntries = 1 << 21;            // number of entries in the database. Will be padded to multiples of other dimension size.
  // constexpr size_t EntrySize = 256;                 // 256B
  // constexpr size_t GSW_L = 5;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 10;                  // GSW for query expansion
  // constexpr size_t PlainMod = 16;
  // constexpr std::array<size_t, 2> CoeffMods = {60, 60}; // log q = 60.


  // ======================================== SPECIAL TEST CASES ====================================================
  // ! ========================== 2048 with 30 + 30 ct mod ==========================
  // constexpr size_t MaxFstDimSz = 512;                  // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 2048;
  // constexpr size_t NumEntries = 1 << 18;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 5;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 10;                   // GSW for query expansion
  // constexpr size_t PlainMod = 16;
  // constexpr std::array<size_t, 3> CoeffMods = {30, 30, 60}; // log q = 60.


  // ! ========================== Test many small mods ==========================
  // constexpr size_t MaxFstDimSz = 512;                  // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 2048;
  // constexpr size_t NumEntries = 1 << 16;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 5;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 20;                   // GSW for query expansion
  // constexpr size_t PlainMod = 16;
  // constexpr std::array<size_t, 4> CoeffMods = {20, 20, 20, 20}; // log q = 60.

  // ! ========================== 2^20 * 1KB = 1GB (special test case when n = 4096) ==========================
  // constexpr size_t MaxFstDimSz = 256;                  // Maximum size of the first dimension. Actual size can only be smaller.
  // ! Keep the GSW_L same as the small test case
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 1 << 20;            // number of entries in the database. Will be padded to multiples of other dimension size.
  // constexpr size_t EntrySize = 1024;                // 1KB
  // constexpr size_t GSW_L = 5;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 10;                   // GSW for query expansion
  // constexpr size_t PlainMod = 46;
  // constexpr std::array<size_t, 3> CoeffMods = { 60, 60, 60 }; // the first two addes up to log q


  // ! ========================== 52 bit ct mods (n=4096)==========================
  // constexpr size_t MaxFstDimSz = 256;                  // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 1 << 16;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 40;
  // constexpr std::array<size_t, 3> CoeffMods = { 52, 52, 52 }; // the first two addes up to log q


  // ! ========================== 53 bit ct mods (n=2048) ==========================
  // constexpr size_t MaxFstDimSz = 512;                  // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 2048;
  // constexpr size_t NumEntries = 1 << 16;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 5;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 10;                   // GSW for query expansion
  // constexpr size_t PlainMod = 11;
  // constexpr std::array<size_t, 2> CoeffMods = {53, 53}; // log q = 53.


  // ! ========================== 113 bit ct mods (n=4096) ==========================
  // constexpr size_t MaxFstDimSz = 256;               // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 4096;
  // constexpr size_t NumEntries = 1 << 13;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 4;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 8;                   // GSW for query expansion
  // constexpr size_t PlainMod = 45;
  // constexpr std::array<size_t, 3> CoeffMods = { 53, 60, 60 }; // the first two addes up to log q
  // // constexpr std::array<size_t, 3> CoeffMods = { 60, 53, 60 }; // the first two addes up to log q



  // ! ========================== 30 bit mod switch, larger pt mod (n=2048)==========================
  // constexpr size_t MaxFstDimSz = 256;                  // Maximum size of the first dimension. Actual size can only be smaller.
  // constexpr size_t PolyDegree = 2048;
  // constexpr size_t NumEntries = 1 << 16;            // number of entries in the database
  // constexpr size_t EntrySize = 0;                   // 0 means calculated automatically. Take the largest possible value.
  // constexpr size_t GSW_L = 5;                       // parameter for GSW scheme
  // constexpr size_t GSW_L_KEY = 10;                   // GSW for query expansion
  // constexpr size_t PlainMod = 16;
  // constexpr std::array<size_t, 2> CoeffMods = {60, 60}; // log q = 60.

} // namespace DatabaseConstants
