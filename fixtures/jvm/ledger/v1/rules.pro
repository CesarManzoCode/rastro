# Keep only the entry point; everything else is shrunk, optimized and obfuscated.
-keep class dev.rastro.ledger.Driver {
    public static void main(java.lang.String[]);
}
-keepattributes SourceFile,LineNumberTable
