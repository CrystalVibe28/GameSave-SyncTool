plugins {
  id("com.android.application") version "8.9.2"
  id("org.jetbrains.kotlin.android") version "2.1.20"
  id("org.jetbrains.kotlin.plugin.compose") version "2.1.20"
  id("com.google.devtools.ksp") version "2.1.20-2.0.1"
}

android {
  namespace = "io.savehub.android"
  compileSdk = 35

  defaultConfig {
    applicationId = "io.savehub.android"
    minSdk = 26
    targetSdk = 35
    versionCode = 1
    versionName = "0.0.1"
    testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
  }

  buildFeatures { compose = true }
  compileOptions {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
  }
  sourceSets.getByName("test").resources.srcDir("../../tests/save-safety")
  testOptions {
    unitTests.isIncludeAndroidResources = true
  }
}

kotlin { jvmToolchain(17) }

dependencies {
  implementation("androidx.activity:activity-compose:1.10.1")
  implementation("androidx.compose.material3:material3:1.3.2")
  implementation("androidx.compose.foundation:foundation:1.8.2")
  implementation("androidx.lifecycle:lifecycle-viewmodel-ktx:2.9.1")
  implementation("androidx.room:room-runtime:2.7.2")
  implementation("androidx.work:work-runtime:2.10.5")
  implementation("com.squareup.okhttp3:okhttp:4.12.0")
  ksp("androidx.room:room-compiler:2.7.2")
  testImplementation("junit:junit:4.13.2")
  testImplementation("org.json:json:20240303")
  testImplementation("org.robolectric:robolectric:4.14.1")
  androidTestImplementation("androidx.test.ext:junit:1.2.1")
  androidTestImplementation("androidx.test:runner:1.6.2")
  androidTestImplementation("androidx.test:core:1.6.1")
}
