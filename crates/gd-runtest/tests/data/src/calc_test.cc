#include "gtest/gtest.h"

#define TEST_ALIAS(a, b) TEST(a, b)

// TEST(Commented, Out) {}

class AddFixture : public ::testing::Test {
 protected:
  int base = 1;
};

class AddParam : public testing::TestWithParam<int> {};

TEST(Add, Small) { EXPECT_EQ(2, 1 + 1); }

TEST_F(AddFixture,
       AddsBase) {
  const char* s = "TEST(Fake, InString)";
}

TEST_P(AddParam, Positive) { EXPECT_GT(GetParam(), 0); }
INSTANTIATE_TEST_SUITE_P(Vals, AddParam, ::testing::Values(1, 2));

template <typename T> class TypedAdd : public ::testing::Test {};
TYPED_TEST_SUITE(TypedAdd, Types);
TYPED_TEST(TypedAdd, Zero) {}

TYPED_TEST_SUITE_P(TypedP);
TYPED_TEST_P(TypedP, Works) {}

namespace {
FRIEND_TEST(Add, Hidden);
}

int main(int argc, char** argv) { return 0; }
