package com.example.multilang;

import static org.junit.Assert.assertEquals;

import org.junit.Test;

public class FailingTest {
  @Test
  public void passes() {
    System.out.println("stdout from passes");
    assertEquals(4, Lib.add(2, 2));
  }

  @Test
  public void fails() {
    assertEquals("deliberate failure", 5, Lib.add(2, 2));
  }
}
