package broken;

public class Broken {
  public int value() {
    String s = 42;
    return s.length() + missing();
  }
}
