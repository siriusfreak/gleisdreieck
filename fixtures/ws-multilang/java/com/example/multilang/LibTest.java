package com.example.multilang;

import static org.junit.Assert.assertEquals;

import java.util.Arrays;
import org.junit.Test;

public class LibTest {
  @Test
  public void addsNumbers() {
    assertEquals(5, Lib.add(2, 3));
  }

  @Test
  public void joinsParts() {
    assertEquals("a, b", Lib.join(Arrays.asList("a", "b")));
  }

  /** Nested test class (scanner sample; not run by the JUnit4 runner of the outer class). */
  public static class Nested {
    @Test
    public void nestedCase() {
      assertEquals(1, Lib.add(0, 1));
    }
  }
}
