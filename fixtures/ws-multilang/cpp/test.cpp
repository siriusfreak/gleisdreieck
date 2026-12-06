#include <gtest/gtest.h>

#include "cpp/lib.h"

TEST(Add, Small) { EXPECT_EQ(multilang::Add(1, 2), 3); }

TEST(Add, Large) { EXPECT_EQ(multilang::Add(1000, 2000), 3000); }

class AddFixture : public ::testing::Test {
 protected:
  int base_ = 10;
};

TEST_F(AddFixture, AddsBase) { EXPECT_EQ(multilang::Add(base_, 1), 11); }

class AddParam : public ::testing::TestWithParam<int> {};

TEST_P(AddParam, Positive) { EXPECT_GT(multilang::Add(GetParam(), 1), 0); }

INSTANTIATE_TEST_SUITE_P(Vals, AddParam, ::testing::Values(1, 2));

template <typename T>
class TypedAdd : public ::testing::Test {};

using AddTypes = ::testing::Types<int, long>;
TYPED_TEST_SUITE(TypedAdd, AddTypes);

TYPED_TEST(TypedAdd, Zero) { EXPECT_EQ(TypeParam(0) + TypeParam(0), TypeParam(0)); }
