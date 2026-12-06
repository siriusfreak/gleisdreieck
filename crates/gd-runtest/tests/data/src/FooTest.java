package com.example.foo;

import org.junit.Test;
import org.junit.jupiter.api.Nested;
import org.junit.jupiter.params.ParameterizedTest;

/** A test with {@code @Test} in a comment: @Test void notATest() {} */
public class FooTest {
  private final String s = "class Fake { @Test void fake() {} }";

  @Test
  public void testAdds() {
    Runnable r = new Runnable() {
      @Override
      public void run() {}
    };
  }

  @Test(expected = IllegalStateException.class)
  public void throwsOnBadInput() throws Exception {
    char c = '{';
  }

  @org.junit.jupiter.api.Test void junit5Style() {}

  @ParameterizedTest
  @ValueSource(ints = {1, 2})
  void parameterized(int x) {}

  public void helper() {}

  @Nested
  class Inner {
    @Test
    void innerTest() {}

    class Deeper {
      @RepeatedTest(3) void deep() {}
    }
  }

  static class NoTests {
    void nothing() {}
  }

  public static void main(String[] args) {
    System.out.println(FooTest.class);
  }
}
