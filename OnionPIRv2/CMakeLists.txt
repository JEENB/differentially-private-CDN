cmake_minimum_required(VERSION 3.13)

# Set build type to Benchmark if not specified
if (NOT CMAKE_BUILD_TYPE)
    set(CMAKE_BUILD_TYPE Benchmark)
endif()

# Compiler: use CC/CXX from the environment (the paper used GCC 11.4, Ubuntu 22.04).
# GCC is recommended; the code uses GCC unroll pragmas.

# Ask every target in this project to compile as C++20
set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)   # fail if the compiler can't do C++20
set(CMAKE_CXX_EXTENSIONS  OFF)        # use -std=c++20, not gnu++20

# Host-specific optimizations (AVX2/AVX-512 for NTT). Disable for portable binaries.
option(ONION_PIR_NATIVE "Compile with -march=native -mtune=native" ON)
# -pg was part of the build used for the paper's measurements; keep it ON to
# reproduce the reported latencies (it writes gmon.out files, which are gitignored).
option(ONION_PIR_PROFILE "Compile with -pg (gprof), as used for the paper" ON)

set(CMAKE_CXX_FLAGS "-O3 -MD")
if (CMAKE_BUILD_TYPE MATCHES Debug)
    set(CMAKE_CXX_FLAGS "-O2 -MD")
endif()
if (ONION_PIR_NATIVE)
    string(APPEND CMAKE_CXX_FLAGS " -march=native -mtune=native")
endif()
if (ONION_PIR_PROFILE)
    string(APPEND CMAKE_CXX_FLAGS " -pg")
endif()

# Intel HEXL is NOT used in the paper (HEXL disabled). If you enable it, point
# HEXL_INCLUDE_DIR at your HEXL install.
option(USE_HEXL "Enable Intel HEXL optimizations" OFF)
if (USE_HEXL)
    message(STATUS "HEXL support enabled.")
    add_compile_definitions(ONIONPIR_USE_HEXL)
    if (HEXL_INCLUDE_DIR)
        include_directories(${HEXL_INCLUDE_DIR})
    endif()
else()
    message(STATUS "HEXL support disabled.")
endif()

option(NOAVX512 "Disable AVX-512" OFF)
option(NOAVX2 "Disable AVX2" OFF)
if (NOAVX512)
    message("Disabling AVX-512")
    add_compile_options(-mno-avx512f)
endif()
if (NOAVX2)
    message("Disabling AVX2")
    add_compile_options(-mno-avx2)
endif()

set(CMAKE_CXX_FLAGS_DEBUG "${CMAKE_CXX_FLAGS_DEBUG} -D_DEBUG")
set(IS_BENCHMARK_BUILD CMAKE_BUILD_TYPE STREQUAL "Benchmark")
if (${IS_BENCHMARK_BUILD})
    add_compile_definitions(_BENCHMARK)
endif ()
set(CMAKE_EXPORT_COMPILE_COMMANDS ON)
project(Onion-PIR)

set(ONION_PIR_NUM_ENTRIES "" CACHE STRING "Logical PIR catalog size")
set(ONION_PIR_ENTRY_SIZE "" CACHE STRING "Logical PIR entry size (0 means auto)")
set(ONION_PIR_MAX_FST_DIM_SZ "" CACHE STRING "Maximum first-dimension size")

function(apply_onion_pir_compile_definitions target_name)
    if (ONION_PIR_NUM_ENTRIES)
        target_compile_definitions(${target_name} PUBLIC ONION_PIR_NUM_ENTRIES=${ONION_PIR_NUM_ENTRIES})
    endif()
    if (ONION_PIR_ENTRY_SIZE)
        target_compile_definitions(${target_name} PUBLIC ONION_PIR_ENTRY_SIZE=${ONION_PIR_ENTRY_SIZE})
    endif()
    if (ONION_PIR_MAX_FST_DIM_SZ)
        target_compile_definitions(${target_name} PUBLIC ONION_PIR_MAX_FST_DIM_SZ=${ONION_PIR_MAX_FST_DIM_SZ})
    endif()
endfunction()

# Automatically find all source files in src/
file(GLOB_RECURSE ALL_SRC_FILES src/*.cpp)
set(COMMON_SRC_FILES ${ALL_SRC_FILES})
list(REMOVE_ITEM COMMON_SRC_FILES
    ${CMAKE_CURRENT_SOURCE_DIR}/src/main.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/src/socket_server_main.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/src/socket_client_main.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/src/pir_gateway_main.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/src/pir_http_client_main.cpp)

add_executable(Onion-PIR ${COMMON_SRC_FILES} src/main.cpp)
add_executable(Onion-PIR-Socket-Server ${COMMON_SRC_FILES} src/socket_server_main.cpp)
add_executable(Onion-PIR-Socket-Client ${COMMON_SRC_FILES} src/socket_client_main.cpp)
add_executable(Onion-PIR-Gateway ${COMMON_SRC_FILES} src/pir_gateway_main.cpp)
add_executable(Onion-PIR-HTTP-Client ${COMMON_SRC_FILES} src/pir_http_client_main.cpp)

# Find and link SEAL library
find_package(SEAL 4.1 REQUIRED)
target_link_libraries(Onion-PIR PUBLIC SEAL::seal)
target_link_libraries(Onion-PIR-Socket-Server PUBLIC SEAL::seal)
target_link_libraries(Onion-PIR-Socket-Client PUBLIC SEAL::seal)
target_link_libraries(Onion-PIR-Gateway PUBLIC SEAL::seal)
target_link_libraries(Onion-PIR-HTTP-Client PUBLIC SEAL::seal)

# Attempt to find Eigen3 quietly
find_package(Eigen3 3.3 QUIET)

if(Eigen3_FOUND)
    message(STATUS "Eigen3 found. Enabling Eigen-specific functionality.")
    target_link_libraries(Onion-PIR PUBLIC Eigen3::Eigen)
    target_link_libraries(Onion-PIR-Socket-Server PUBLIC Eigen3::Eigen)
    target_link_libraries(Onion-PIR-Socket-Client PUBLIC Eigen3::Eigen)
    target_link_libraries(Onion-PIR-Gateway PUBLIC Eigen3::Eigen)
    target_link_libraries(Onion-PIR-HTTP-Client PUBLIC Eigen3::Eigen)
    target_compile_definitions(Onion-PIR PUBLIC HAVE_EIGEN)
    target_compile_definitions(Onion-PIR-Socket-Server PUBLIC HAVE_EIGEN)
    target_compile_definitions(Onion-PIR-Socket-Client PUBLIC HAVE_EIGEN)
    target_compile_definitions(Onion-PIR-Gateway PUBLIC HAVE_EIGEN)
    target_compile_definitions(Onion-PIR-HTTP-Client PUBLIC HAVE_EIGEN)
else()
    message(WARNING "Eigen3 not found. Skipping Eigen-specific code.")
    target_compile_definitions(Onion-PIR PUBLIC SKIP_EIGEN)
    target_compile_definitions(Onion-PIR-Socket-Server PUBLIC SKIP_EIGEN)
    target_compile_definitions(Onion-PIR-Socket-Client PUBLIC SKIP_EIGEN)
    target_compile_definitions(Onion-PIR-Gateway PUBLIC SKIP_EIGEN)
    target_compile_definitions(Onion-PIR-HTTP-Client PUBLIC SKIP_EIGEN)
endif()

# Include directories
target_include_directories(Onion-PIR PUBLIC src/includes)
target_include_directories(Onion-PIR-Socket-Server PUBLIC src/includes)
target_include_directories(Onion-PIR-Socket-Client PUBLIC src/includes)
target_include_directories(Onion-PIR-Gateway PUBLIC src/includes)
target_include_directories(Onion-PIR-HTTP-Client PUBLIC src/includes)

apply_onion_pir_compile_definitions(Onion-PIR)
apply_onion_pir_compile_definitions(Onion-PIR-Socket-Server)
apply_onion_pir_compile_definitions(Onion-PIR-Socket-Client)
apply_onion_pir_compile_definitions(Onion-PIR-Gateway)
apply_onion_pir_compile_definitions(Onion-PIR-HTTP-Client)
