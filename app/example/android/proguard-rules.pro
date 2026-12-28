# JNA finds these by their names, and the order of their fields by an annotation
-keep class com.sun.jna.** { *; }
-keep class * extends com.sun.jna.** { *; }
-keepattributes RuntimeVisibleAnnotations
-dontwarn java.awt.**

# Without lines, a report of an exception only names the function
-keepattributes LineNumberTable,SourceFile
