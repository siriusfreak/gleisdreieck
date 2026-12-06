#include <cstdio>

#include "cpp/lib.h"

int main(int argc, char** argv) {
  std::printf("sum=%d argc=%d\n", multilang::Add(2, 3), argc);
  return 0;
}
