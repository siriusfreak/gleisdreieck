#include <gtest/gtest.h>

#include "cpp/lib.h"

TEST(Failing, Passes) { EXPECT_EQ(multilang::Add(1, 1), 2); }

TEST(Failing, Fails) { EXPECT_EQ(multilang::Add(1, 1), 3) << "deliberate failure"; }
