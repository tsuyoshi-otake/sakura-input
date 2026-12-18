# With Ninja on Windows, a POSIX ar.exe on PATH is not a COFF librarian.
find_program(ARCHIVER_MSVC NAMES lib.exe REQUIRED)
set(CMAKE_AR "${ARCHIVER_MSVC}" CACHE FILEPATH "" FORCE)
set(CMAKE_SYSTEM_PROCESSOR AMD64)
