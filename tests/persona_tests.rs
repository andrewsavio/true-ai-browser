use std::time::Duration;

use true_ai_browser::{
    BrandVersionType, BrowserError, ClientConfig, OperatingSystem, Persona, PersonaCatalog,
    PersonaId, PersonaParts, PseudoHeader, UserAgentBrandVersion, format_brand_version_list,
    generate_brand_version_list,
};

#[test]
fn test_primary_win11_chrome_159_profile_pinned_and_coherent() {
    let p = Persona::win11_chrome_159();
    assert!(p.validate_coherence().is_ok());
    assert_eq!(p.id(), "win11-x86_64-chrome-159");
    assert_eq!(p.persona_id(), PersonaId::Chrome159Win11X64);
    assert_eq!(p.os(), OperatingSystem::Windows);
    assert_eq!(p.major_version(), 159);
    assert_eq!(p.full_version(), "159.0.8154.33");
    assert_eq!(
        p.user_agent(),
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36"
    );
    assert_eq!(
        p.client_hints().sec_ch_ua,
        "\"Google Chrome\";v=\"159\", \"Not/A)Brand\";v=\"8\", \"Chromium\";v=\"159\""
    );
    assert_eq!(
        p.client_hints().sec_ch_ua_full_version_list,
        "\"Google Chrome\";v=\"159.0.8154.33\", \"Not/A)Brand\";v=\"8.0.0.0\", \"Chromium\";v=\"159.0.8154.33\""
    );
    assert!(p.tls().curves.iter().any(|c| c == "X25519MLKEM768"));
    assert!(p.tls().alps_new_codepoint);
    assert_eq!(
        p.http2().akamai_string(),
        "1:65536;2:0;4:6291456;6:262144|15663105|0|m,a,s,p"
    );
    assert_eq!(p.input_device().max_touch_points, 0);
    assert!(p.input_device().has_fine_pointer);
    assert!(p.input_device().has_hover);
    assert_eq!(p.input_device().poll_rate_hz, 125);
}

#[test]
fn test_chromium_grease_brand_generator_exact_vectors() {
    let list_159_major = generate_brand_version_list(
        159,
        Some("Google Chrome"),
        "159",
        BrandVersionType::MajorVersion,
    )
    .expect("seed=159 must succeed");
    assert_eq!(
        format_brand_version_list(&list_159_major).unwrap(),
        "\"Google Chrome\";v=\"159\", \"Not/A)Brand\";v=\"8\", \"Chromium\";v=\"159\""
    );

    let list_159_full = generate_brand_version_list(
        159,
        Some("Google Chrome"),
        "159.0.8154.33",
        BrandVersionType::FullVersion,
    )
    .expect("seed=159 full version must succeed");
    assert_eq!(
        format_brand_version_list(&list_159_full).unwrap(),
        "\"Google Chrome\";v=\"159.0.8154.33\", \"Not/A)Brand\";v=\"8.0.0.0\", \"Chromium\";v=\"159.0.8154.33\""
    );

    let list_120 = generate_brand_version_list(
        120,
        Some("Google Chrome"),
        "120",
        BrandVersionType::MajorVersion,
    )
    .expect("seed=120 must succeed");
    assert_eq!(
        format_brand_version_list(&list_120).unwrap(),
        "\"Not_A Brand\";v=\"8\", \"Chromium\";v=\"120\", \"Google Chrome\";v=\"120\""
    );

    let list_131 = generate_brand_version_list(
        131,
        Some("Google Chrome"),
        "131",
        BrandVersionType::MajorVersion,
    )
    .expect("seed=131 must succeed");
    assert_eq!(
        format_brand_version_list(&list_131).unwrap(),
        "\"Google Chrome\";v=\"131\", \"Chromium\";v=\"131\", \"Not_A Brand\";v=\"24\""
    );

    let err = generate_brand_version_list(
        0,
        Some("Google Chrome"),
        "0",
        BrandVersionType::MajorVersion,
    )
    .expect_err("seed=0 must fail");
    assert!(matches!(
        err,
        BrowserError::PersonaCoherence(_) | BrowserError::InvalidInput(_)
    ));
}

#[test]
fn test_persona_catalog_extensibility_and_unknown_error() {
    let mut catalog = PersonaCatalog::default();

    let win11 = catalog
        .get(&PersonaId::Chrome159Win11X64)
        .expect("win11 chrome 159 registered");
    assert!(win11.validate_coherence().is_ok());

    for id in [
        "macos-arm64-chrome-159",
        "linux-x86_64-chrome-159",
        "win11-x86_64-chrome-120",
    ] {
        let p = catalog.get_by_str(id).expect("built-in persona registered");
        assert!(p.validate_coherence().is_ok());
    }

    let unknown = catalog.get_by_str("safari-18-ios");
    assert!(matches!(unknown, Err(BrowserError::UnknownPersona(_))));

    // Build and register a coherent custom Chrome 158 profile using PersonaParts
    let mut custom_parts = Persona::win11_chrome_159().to_parts();
    custom_parts.id = "win11-x86_64-chrome-158".to_string();
    custom_parts.major_version = 158;
    custom_parts.full_version = "158.0.7500.12".to_string();
    custom_parts.user_agent =
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36"
            .to_string();
    custom_parts.client_hints.sec_ch_ua = format_brand_version_list(
        &generate_brand_version_list(
            158,
            Some("Google Chrome"),
            "158",
            BrandVersionType::MajorVersion,
        )
        .unwrap(),
    )
    .unwrap();
    custom_parts.client_hints.sec_ch_ua_full_version_list = format_brand_version_list(
        &generate_brand_version_list(
            158,
            Some("Google Chrome"),
            "158.0.7500.12",
            BrandVersionType::FullVersion,
        )
        .unwrap(),
    )
    .unwrap();

    let custom_persona = Persona::try_new(custom_parts).expect("coherent custom persona");
    catalog
        .register(custom_persona)
        .expect("custom persona registration succeeds");
    assert!(
        catalog
            .get(&PersonaId::Custom("win11-x86_64-chrome-158".to_string()))
            .is_ok()
    );
}

#[test]
fn test_coherence_rejects_cross_layer_mutations_gate_a8_a10() {
    let assert_rejected = |label: &str, mutator: &dyn Fn(&mut true_ai_browser::PersonaParts)| {
        let mut parts = Persona::win11_chrome_159().to_parts();
        mutator(&mut parts);
        let res = Persona::try_new(parts);
        assert!(
            matches!(res, Err(BrowserError::PersonaCoherence(_))),
            "expected PersonaCoherence error for mutation '{label}', got: {res:?}"
        );
    };

    // 1. UA version mismatch
    assert_rejected("ua_version_mismatch", &|p| {
        p.user_agent = p.user_agent.replace("Chrome/159.0.0.0", "Chrome/158.0.0.0");
    });

    // 2. UA OS mismatch
    assert_rejected("ua_os_mismatch", &|p| {
        p.user_agent =
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36"
                .to_string();
    });

    // 3. Foreign UA token
    assert_rejected("foreign_ua_token", &|p| {
        p.user_agent.push_str(" Firefox/159.0");
    });

    // 4. sec-ch-ua wrong GREASE order
    assert_rejected("sec_ch_ua_wrong_order", &|p| {
        p.client_hints.sec_ch_ua =
            "\"Chromium\";v=\"159\", \"Google Chrome\";v=\"159\", \"Not/A)Brand\";v=\"8\""
                .to_string();
    });

    // 5. sec-ch-ua-full-version-list wrong patch
    assert_rejected("sec_ch_ua_full_wrong_patch", &|p| {
        p.client_hints.sec_ch_ua_full_version_list =
            p.client_hints
                .sec_ch_ua_full_version_list
                .replace("159.0.8154.33", "159.0.8154.99");
    });

    // 6. sec-ch-ua-platform mismatch
    assert_rejected("sec_ch_ua_platform_mismatch", &|p| {
        p.client_hints.platform = "\"Linux\"".to_string();
    });

    // 7. sec-ch-ua-mobile mismatch
    assert_rejected("sec_ch_ua_mobile_mismatch", &|p| {
        p.client_hints.mobile = "?1".to_string();
    });

    // 8. Missing X25519MLKEM768 on Chrome 159
    assert_rejected("missing_mlkem_on_159", &|p| {
        p.tls.curves.retain(|c| c != "X25519MLKEM768");
    });

    // 9. alps_new_codepoint = false on Chrome 159
    assert_rejected("old_alps_on_159", &|p| {
        p.tls.alps_new_codepoint = false;
    });

    // 10a. grease = false
    assert_rejected("tls_grease_false", &|p| {
        p.tls.grease = false;
    });

    // 10b. permute_extensions = false
    assert_rejected("tls_permute_false", &|p| {
        p.tls.permute_extensions = false;
    });

    // 10c. alpn without h2 first
    assert_rejected("tls_alpn_http1_only", &|p| {
        p.tls.alpn = vec!["http/1.1".to_string()];
    });

    // 11. Chrome 120 falsely adding X25519MLKEM768
    {
        let mut p120 = Persona::win11_chrome_120().to_parts();
        p120.tls.curves.insert(0, "X25519MLKEM768".to_string());
        let res = Persona::try_new(p120);
        assert!(matches!(res, Err(BrowserError::PersonaCoherence(_))));
    }

    // 12a. H2 pseudo_order m,s,a,p
    assert_rejected("h2_pseudo_order_msap", &|p| {
        p.http2.pseudo_order = [
            PseudoHeader::Method,
            PseudoHeader::Scheme,
            PseudoHeader::Authority,
            PseudoHeader::Path,
        ];
    });

    // 12b. H2 pseudo_order m,p,a,s
    assert_rejected("h2_pseudo_order_mpas", &|p| {
        p.http2.pseudo_order = [
            PseudoHeader::Method,
            PseudoHeader::Path,
            PseudoHeader::Authority,
            PseudoHeader::Scheme,
        ];
    });

    // 13a. H2 connection_window_update != 15663105
    assert_rejected("h2_wrong_window_update", &|p| {
        p.http2.connection_window_update = 65535;
    });

    // 13b. H2 send_priority_frames = true
    assert_rejected("h2_priority_frames_true", &|p| {
        p.http2.send_priority_frames = true;
    });

    // 13c. H2 settings with ID 3
    assert_rejected("h2_settings_with_id3", &|p| {
        p.http2.settings.push((3, 100));
    });

    // 14a. Header template uppercase User-Agent
    assert_rejected("header_uppercase", &|p| {
        if let Some(h) = p.headers.navigate_order.iter_mut().find(|h| *h == "user-agent") {
            *h = "User-Agent".to_string();
        }
    });

    // 14b. Header template swapped accept before user-agent
    assert_rejected("header_accept_before_ua", &|p| {
        let ua_idx = p
            .headers
            .navigate_order
            .iter()
            .position(|h| h == "user-agent")
            .unwrap();
        let acc_idx = p
            .headers
            .navigate_order
            .iter()
            .position(|h| h == "accept")
            .unwrap();
        p.headers.navigate_order.swap(ua_idx, acc_idx);
    });

    // 14c. Header template missing sec-fetch-site
    assert_rejected("header_missing_sec_fetch_site", &|p| {
        p.headers.fetch_order.retain(|h| h != "sec-fetch-site");
    });

    // 15a. InputDeviceStory desktop with max_touch_points = 5
    assert_rejected("input_desktop_touch_points", &|p| {
        p.input_device.max_touch_points = 5;
    });

    // 15b. InputDeviceStory desktop with has_fine_pointer = false
    assert_rejected("input_desktop_no_fine_pointer", &|p| {
        p.input_device.has_fine_pointer = false;
    });

    // 15c. InputDeviceStory poll_rate_hz = 0
    assert_rejected("input_zero_poll_rate", &|p| {
        p.input_device.poll_rate_hz = 0;
    });
}

#[test]
fn test_persona_json_roundtrip_and_tampered_deserialize_rejection() {
    let original = Persona::win11_chrome_159();
    let json = serde_json::to_string_pretty(&original).expect("serialize Persona");
    let decoded: Persona = serde_json::from_str(&json).expect("deserialize valid Persona");
    assert_eq!(decoded, original);

    let tampered = json.replace("\"X25519MLKEM768\"", "\"P-521\"");
    assert_ne!(tampered, json);
    let err = serde_json::from_str::<Persona>(&tampered);
    assert!(err.is_err(), "tampered JSON must be rejected by Deserialize");
}

#[test]
fn test_client_config_validation() {
    assert!(ClientConfig::default().validate().is_ok());

    let bad = ClientConfig {
        max_critical_ch_retries: 2,
        ..Default::default()
    };
    assert!(matches!(bad.validate(), Err(BrowserError::Config(_))));

    let mut bad = ClientConfig::default();
    bad.decompression.max_decompressed_bytes = 0;
    assert!(matches!(bad.validate(), Err(BrowserError::Config(_))));

    let mut bad = ClientConfig::default();
    bad.pool.max_connections_per_origin = 0;
    assert!(matches!(bad.validate(), Err(BrowserError::Config(_))));

    let mut bad = ClientConfig::default();
    bad.behavior.iki_log_sigma = 0.0;
    assert!(matches!(bad.validate(), Err(BrowserError::Config(_))));

    let bad = ClientConfig {
        request_timeout: Duration::ZERO,
        ..Default::default()
    };
    assert!(matches!(bad.validate(), Err(BrowserError::Config(_))));
}

#[test]
fn test_grease_brand_sanitization_rejects_whitespace_and_injection() {
    for bad_brand in ["", "   ", " Google Chrome", "Google Chrome ", "Evil\";v=\"99", "Bad\\Brand", "Bad\r\nBrand", "Bad\0Brand"] {
        let err = generate_brand_version_list(
            159,
            Some(bad_brand),
            "159",
            BrandVersionType::MajorVersion,
        );
        assert!(
            matches!(err, Err(BrowserError::PersonaCoherence(_))),
            "expected PersonaCoherence error for brand '{bad_brand:?}', got {err:?}"
        );
    }

    for bad_ver in ["", "   ", " 159", "159\"", "159\\", "159\r\n"] {
        let err = generate_brand_version_list(
            159,
            Some("Google Chrome"),
            bad_ver,
            BrandVersionType::MajorVersion,
        );
        assert!(
            matches!(err, Err(BrowserError::PersonaCoherence(_))),
            "expected PersonaCoherence error for version '{bad_ver:?}', got {err:?}"
        );
    }

    // Direct format_brand_version_list validation
    for (brand, version) in [
        ("   ", "159"),
        ("Evil\";v=\"99", "159"),
        ("Bad\\Brand", "159"),
        ("Bad\nBrand", "159"),
        ("Google Chrome", "159\";x=\"1"),
        ("Google Chrome", "159\r\n"),
    ] {
        let list = [UserAgentBrandVersion {
            brand: brand.to_string(),
            version: version.to_string(),
        }];
        let err = format_brand_version_list(&list);
        assert!(
            matches!(err, Err(BrowserError::PersonaCoherence(_))),
            "expected format_brand_version_list to reject ({brand:?}, {version:?}), got {err:?}"
        );
    }

    // None brand remains valid (2-brand list)
    let two_brand = generate_brand_version_list(159, None, "159", BrandVersionType::MajorVersion)
        .expect("None brand should produce 2-brand GREASE + Chromium list");
    assert_eq!(two_brand.len(), 2);
    assert!(format_brand_version_list(&two_brand).is_ok());
}

#[test]
fn test_challenger_17_coherence_bypasses_and_catalog_overwrite_rejected() {
    let assert_rejected = |label: &str, mutator: &dyn Fn(&mut PersonaParts)| {
        let mut parts = Persona::win11_chrome_159().to_parts();
        mutator(&mut parts);
        let json = serde_json::to_string(&parts).expect("serialize mutated parts");
        let res = Persona::try_new(parts);
        assert!(
            matches!(res, Err(BrowserError::PersonaCoherence(_))),
            "try_new expected PersonaCoherence for '{label}', got {res:?}"
        );
        let deser_res = serde_json::from_str::<Persona>(&json);
        assert!(
            deser_res.is_err(),
            "serde Deserialize expected error for '{label}', got {deser_res:?}"
        );
    };

    // 1. CRLF injection in user_agent
    assert_rejected("crlf_injection_in_user_agent", &|p| {
        p.user_agent.push_str("\r\nX-Injected: pwned");
    });

    // 2. CRLF injection in accept_language
    assert_rejected("crlf_injection_in_accept_language", &|p| {
        p.accept_language = "en-US\r\nX-Injected: 1".to_string();
    });

    // 3. CRLF injection in navigate_priority (and other header strings)
    assert_rejected("crlf_injection_in_navigate_priority", &|p| {
        p.headers.navigate_priority = "u=0, i\r\nX-Evil: 1".to_string();
    });
    assert_rejected("nul_in_fetch_accept", &|p| {
        p.headers.fetch_accept = "*/*\0".to_string();
    });

    // 4. Invalid header name with internal space and colon
    assert_rejected("invalid_header_name_internal_space_and_colon", &|p| {
        p.headers.navigate_order.push("x bad:header".to_string());
    });

    // 5. Misordered sec-fetch-dest and sec-ch-ua-platform (and referer / cookie)
    assert_rejected("misordered_sec_fetch_dest_and_sec_ch_ua_platform", &|p| {
        p.headers.navigate_order.retain(|h| h != "sec-fetch-dest" && h != "sec-ch-ua-platform");
        p.headers.navigate_order.insert(0, "sec-fetch-dest".to_string());
        p.headers.navigate_order.push("sec-ch-ua-platform".to_string());
    });
    assert_rejected("misordered_fetch_sec_ch_ua_mobile", &|p| {
        let i1 = p.headers.fetch_order.iter().position(|h| h == "sec-ch-ua-mobile").unwrap();
        let i2 = p.headers.fetch_order.iter().position(|h| h == "sec-ch-ua-platform").unwrap();
        p.headers.fetch_order.swap(i1, i2);
    });
    assert_rejected("misordered_referer_after_accept_encoding", &|p| {
        p.headers.navigate_order.retain(|h| h != "referer");
        let ae = p.headers.navigate_order.iter().position(|h| h == "accept-encoding").unwrap();
        p.headers.navigate_order.insert(ae + 1, "referer".to_string());
    });

    // 6. Windows bogus arch and missing Windows NT in UA
    assert_rejected("windows_bogus_arch_and_missing_win_nt_in_ua", &|p| {
        p.arch = "bogus_arch".to_string();
        p.bitness = "128".to_string();
        p.client_hints.arch = "\"bogus_arch\"".to_string();
        p.client_hints.bitness = "\"128\"".to_string();
        p.user_agent =
            "Mozilla/5.0 (TotallyFakeOS) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36"
                .to_string();
    });

    // 7. Windows claiming mobile=true and Pixel 9 model
    assert_rejected("windows_claiming_mobile_true_and_pixel_model", &|p| {
        p.mobile = true;
        p.model = "Pixel 9".to_string();
        p.client_hints.mobile = "?1".to_string();
        p.client_hints.model = "\"Pixel 9\"".to_string();
        p.input_device.has_fine_pointer = false;
        p.input_device.has_hover = false;
        p.input_device.max_touch_points = 5;
        p.user_agent =
            "Mozilla/5.0 (Linux; Android 14; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36"
                .to_string();
    });

    // 8. Android OS with mobile=false and desktop input
    assert_rejected("android_os_with_mobile_false_desktop_input", &|p| {
        p.id = "android-fake-desktop".to_string();
        p.os = OperatingSystem::Android;
        p.arch = "arm".to_string();
        p.os_version = "14.0.0".to_string();
        p.mobile = false;
        p.client_hints.platform = "\"Android\"".to_string();
        p.client_hints.arch = "\"arm\"".to_string();
        p.client_hints.platform_version = "\"14.0.0\"".to_string();
        p.user_agent =
            "Mozilla/5.0 (Linux; Android 14; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36"
                .to_string();
    });

    // 9. Linux with non-empty os_version
    assert_rejected("linux_with_nonempty_os_version", &|p| {
        let mut linux = Persona::linux_x86_64_chrome_159().to_parts();
        linux.os_version = "19.0.0".to_string();
        linux.client_hints.platform_version = "\"19.0.0\"".to_string();
        *p = linux;
    });

    // 10. Dual Chrome token + bogus os_version
    assert_rejected("dual_chrome_token_159_and_120", &|p| {
        p.user_agent =
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Chrome/120.0.0.0 Safari/537.36"
                .to_string();
    });
    assert_rejected("windows_bogus_os_version", &|p| {
        p.os_version = "not-a-version".to_string();
        p.client_hints.platform_version = "\"not-a-version\"".to_string();
    });

    // 11. Bogus expected_ja4_prefix
    assert_rejected("bogus_expected_ja4_prefix_t13d_bogus_h2", &|p| {
        p.tls.expected_ja4_prefix = "t13d_bogus_h2".to_string();
    });
    assert_rejected("wrong_cipher_count_expected_ja4_prefix", &|p| {
        p.tls.expected_ja4_prefix = "t13d9916h2".to_string();
    });

    // 12. TLS curves X25519 before X25519MLKEM768
    assert_rejected("tls_curves_x25519_before_mlkem", &|p| {
        p.tls.curves = vec![
            "X25519".to_string(),
            "X25519MLKEM768".to_string(),
            "P-256".to_string(),
        ];
    });

    // 13. Duplicate and empty TLS alpn, curves, sigalgs
    assert_rejected("duplicate_tls_alpn", &|p| {
        p.tls.alpn.push("h2".to_string());
    });
    assert_rejected("empty_tls_alpn_entry", &|p| {
        p.tls.alpn.push(String::new());
    });
    assert_rejected("duplicate_tls_curve", &|p| {
        p.tls.curves.push("X25519".to_string());
    });
    assert_rejected("empty_tls_sigalg_entry", &|p| {
        p.tls.sigalgs.push(String::new());
    });

    // 14. accept_encoding substring garbage
    assert_rejected("accept_encoding_substring_garbage_br_zstd", &|p| {
        p.headers.accept_encoding = "notbrotli-br-notzstd-zstd".to_string();
    });

    // 15. full_version leading zero 0159
    assert_rejected("full_version_leading_zero_0159", &|p| {
        p.full_version = "0159.0.8154.33".to_string();
        p.client_hints.sec_ch_ua_full_version_list = format_brand_version_list(
            &generate_brand_version_list(
                159,
                Some("Google Chrome"),
                "0159.0.8154.33",
                BrandVersionType::FullVersion,
            )
            .unwrap(),
        )
        .unwrap();
    });

    // 16. full_version u32 overflow in minor segment
    assert_rejected("full_version_u32_overflow_minor_segment", &|p| {
        p.full_version = "159.999999999999999999999.0.0".to_string();
        p.client_hints.sec_ch_ua_full_version_list = format_brand_version_list(
            &generate_brand_version_list(
                159,
                Some("Google Chrome"),
                "159.999999999999999999999.0.0",
                BrandVersionType::FullVersion,
            )
            .unwrap(),
        )
        .unwrap();
    });

    // 17. id leading/trailing whitespace
    assert_rejected("id_leading_trailing_whitespace", &|p| {
        p.id = " win11-x86_64-chrome-159 ".to_string();
    });

    // Built-in reserved ID binding (cannot assign win11-x86_64-chrome-159 to macOS)
    {
        let mut mac_parts = Persona::macos_arm64_chrome_159().to_parts();
        mac_parts.id = PersonaId::WIN11_X64_CHROME_159_STR.to_string();
        let res = Persona::try_new(mac_parts);
        assert!(matches!(res, Err(BrowserError::PersonaCoherence(_))));
    }

    // PersonaCatalog::register rejects overwriting existing IDs (both built-in and custom)
    let mut catalog = PersonaCatalog::default();
    let dup_builtin = Persona::win11_chrome_159();
    assert!(matches!(
        catalog.register(dup_builtin.clone()),
        Err(BrowserError::PersonaCoherence(_))
    ));
    assert!(matches!(
        catalog.register_or_replace(dup_builtin),
        Err(BrowserError::PersonaCoherence(_))
    ));

    let mut custom_parts = Persona::win11_chrome_159().to_parts();
    custom_parts.id = "custom-win11-chrome-159".to_string();
    let custom = Persona::try_new(custom_parts).unwrap();
    catalog.register(custom.clone()).unwrap();
    assert!(matches!(
        catalog.register(custom.clone()),
        Err(BrowserError::PersonaCoherence(_))
    ));
    assert!(catalog.register_or_replace(custom).is_ok());
}

#[test]
fn test_valid_android_mobile_persona_accepted() {
    let mut parts = Persona::win11_chrome_159().to_parts();
    parts.id = "android-arm64-chrome-159".to_string();
    parts.os = OperatingSystem::Android;
    parts.os_version = "14.0.0".to_string();
    parts.arch = "arm".to_string();
    parts.bitness = "64".to_string();
    parts.mobile = true;
    parts.wow64 = false;
    parts.model = "Pixel 9".to_string();
    parts.user_agent =
        "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Mobile Safari/537.36"
            .to_string();
    parts.client_hints.platform = "\"Android\"".to_string();
    parts.client_hints.platform_version = "\"14.0.0\"".to_string();
    parts.client_hints.arch = "\"arm\"".to_string();
    parts.client_hints.bitness = "\"64\"".to_string();
    parts.client_hints.mobile = "?1".to_string();
    parts.client_hints.wow64 = "?0".to_string();
    parts.client_hints.model = "\"Pixel 9\"".to_string();
    parts.input_device.poll_rate_hz = 120;
    parts.input_device.has_fine_pointer = false;
    parts.input_device.has_hover = false;
    parts.input_device.max_touch_points = 5;

    let android = Persona::try_new(parts).expect("coherent Android persona should succeed");
    assert_eq!(android.os(), OperatingSystem::Android);
    assert!(android.mobile());
}

#[test]
fn test_client_config_validation_duration_max_and_operational_invariants() {
    // Duration::MAX rejected across all Duration fields so validated config always serializes cleanly
    let cfg = ClientConfig {
        request_timeout: Duration::MAX,
        ..Default::default()
    };
    assert!(matches!(cfg.validate(), Err(BrowserError::Config(_))));

    let mut cfg = ClientConfig::default();
    cfg.tls.connect_timeout = Duration::MAX;
    assert!(matches!(cfg.validate(), Err(BrowserError::Config(_))));

    let mut cfg = ClientConfig::default();
    cfg.tls.handshake_timeout = Duration::MAX;
    assert!(matches!(cfg.validate(), Err(BrowserError::Config(_))));

    let mut cfg = ClientConfig::default();
    cfg.pool.idle_timeout = Duration::MAX;
    cfg.pool.max_connection_age = Duration::MAX;
    assert!(matches!(cfg.validate(), Err(BrowserError::Config(_))));

    let mut cfg = ClientConfig::default();
    cfg.pool.keep_alive_interval = Some(Duration::MAX);
    assert!(matches!(cfg.validate(), Err(BrowserError::Config(_))));

    let mut cfg = ClientConfig::default();
    cfg.pool.acquire_timeout = Duration::MAX;
    assert!(matches!(cfg.validate(), Err(BrowserError::Config(_))));

    let mut cfg = ClientConfig::default();
    cfg.proxy.connect_timeout = Duration::MAX;
    assert!(matches!(cfg.validate(), Err(BrowserError::Config(_))));

    let mut cfg = ClientConfig::default();
    cfg.proxy.quarantine_base_cooldown = Duration::MAX;
    cfg.proxy.quarantine_max_cooldown = Duration::MAX;
    assert!(matches!(cfg.validate(), Err(BrowserError::Config(_))));

    let mut cfg = ClientConfig::default();
    cfg.audit.soak_duration = Duration::MAX;
    assert!(matches!(cfg.validate(), Err(BrowserError::Config(_))));

    // keep_alive_interval > idle_timeout rejected
    let mut cfg = ClientConfig::default();
    cfg.pool.keep_alive_interval = Some(Duration::from_secs(100));
    cfg.pool.idle_timeout = Duration::from_secs(90);
    assert!(matches!(cfg.validate(), Err(BrowserError::Config(_))));

    // soak_duration == ZERO rejected
    let mut cfg = ClientConfig::default();
    cfg.audit.soak_duration = Duration::ZERO;
    assert!(matches!(cfg.validate(), Err(BrowserError::Config(_))));

    // follow_redirects && max_redirects == 0 rejected
    let mut cfg = ClientConfig::default();
    cfg.redirect.follow_redirects = true;
    cfg.redirect.max_redirects = 0;
    assert!(matches!(cfg.validate(), Err(BrowserError::Config(_))));

    // follow_redirects == false && max_redirects == 0 allowed
    let mut cfg = ClientConfig::default();
    cfg.redirect.follow_redirects = false;
    cfg.redirect.max_redirects = 0;
    assert!(cfg.validate().is_ok());

    // empty custom_root_ca_pem rejected
    let mut cfg = ClientConfig::default();
    cfg.tls.custom_root_ca_pem = Some(Vec::new());
    assert!(matches!(cfg.validate(), Err(BrowserError::Config(_))));

    // live_audit_enabled = true with live_reflector_url = None allowed (default reflector fallback)
    let mut cfg = ClientConfig::default();
    cfg.audit.live_audit_enabled = true;
    cfg.audit.live_reflector_url = None;
    assert!(cfg.validate().is_ok());

    // live_reflector_url = Some("") rejected
    let mut cfg = ClientConfig::default();
    cfg.audit.live_reflector_url = Some("   ".to_string());
    assert!(matches!(cfg.validate(), Err(BrowserError::Config(_))));

    // Valid default config serializes cleanly after validate()
    let ok_cfg = ClientConfig::default();
    assert!(ok_cfg.validate().is_ok());
    assert!(serde_json::to_string(&ok_cfg).is_ok());
}

#[test]
fn test_challenger_iter2_bypasses_and_config_urls_rejected() {
    let assert_rejected = |label: &str, base: PersonaParts, mutator: &dyn Fn(&mut PersonaParts)| {
        let mut parts = base;
        mutator(&mut parts);
        let json = serde_json::to_string(&parts).expect("serialize mutated parts");
        let res = Persona::try_new(parts);
        assert!(
            matches!(res, Err(BrowserError::PersonaCoherence(_))),
            "try_new expected PersonaCoherence for '{label}', got {res:?}"
        );
        let deser_res = serde_json::from_str::<Persona>(&json);
        assert!(
            deser_res.is_err(),
            "serde Deserialize expected error for '{label}', got {deser_res:?}"
        );
    };

    let make_android_parts = || {
        let mut parts = Persona::win11_chrome_159().to_parts();
        parts.id = "android-arm64-chrome-159".to_string();
        parts.os = OperatingSystem::Android;
        parts.os_version = "14.0.0".to_string();
        parts.arch = "arm".to_string();
        parts.bitness = "64".to_string();
        parts.mobile = true;
        parts.wow64 = false;
        parts.model = "Pixel 9".to_string();
        parts.user_agent =
            "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Mobile Safari/537.36"
                .to_string();
        parts.client_hints.platform = "\"Android\"".to_string();
        parts.client_hints.platform_version = "\"14.0.0\"".to_string();
        parts.client_hints.arch = "\"arm\"".to_string();
        parts.client_hints.bitness = "\"64\"".to_string();
        parts.client_hints.mobile = "?1".to_string();
        parts.client_hints.wow64 = "?0".to_string();
        parts.client_hints.model = "\"Pixel 9\"".to_string();
        parts.input_device.poll_rate_hz = 120;
        parts.input_device.has_fine_pointer = false;
        parts.input_device.has_hover = false;
        parts.input_device.max_touch_points = 5;
        parts
    };

    // Valid empty reduced-UA model on Android remains accepted
    {
        let mut ok_android = make_android_parts();
        ok_android.model = String::new();
        ok_android.client_hints.model = "\"\"".to_string();
        assert!(Persona::try_new(ok_android).is_ok());
    }

    // 1. Android model Structured Header quote & backslash injection
    assert_rejected("android_model_sf_quote_injection", make_android_parts(), &|p| {
        p.model = "Pixel\";v=\"9".to_string();
        p.client_hints.model = "\"Pixel\";v=\"9\"".to_string();
    });
    assert_rejected("android_model_sf_backslash_injection", make_android_parts(), &|p| {
        p.model = "Pixel\\9".to_string();
        p.client_hints.model = "\"Pixel\\9\"".to_string();
    });

    // 2. Android model whitespace-only and leading/trailing spaces
    assert_rejected("android_model_whitespace_only", make_android_parts(), &|p| {
        p.model = "   ".to_string();
        p.client_hints.model = "\"   \"".to_string();
    });
    assert_rejected("android_model_leading_space", make_android_parts(), &|p| {
        p.model = " Pixel 9".to_string();
        p.client_hints.model = "\" Pixel 9\"".to_string();
    });
    assert_rejected("android_model_non_ascii_emoji", make_android_parts(), &|p| {
        p.model = "Pixel🚀".to_string();
        p.client_hints.model = "\"Pixel🚀\"".to_string();
    });

    let win11 = || Persona::win11_chrome_159().to_parts();

    // 3. Chrome/ inside OS parenthetical comment
    assert_rejected("ua_chrome_in_comment_with_spaces", win11(), &|p| {
        p.user_agent =
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64; Chrome/159.0.0.0 ) AppleWebKit/537.36 (KHTML, like Gecko) Safari/537.36"
                .to_string();
    });

    // 4. Invalid UA prefix (not Mozilla/5.0 ()
    assert_rejected("ua_invalid_prefix_no_mozilla", win11(), &|p| {
        p.user_agent =
            "EvilBot/1.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/159.0.0.0 Safari/537.36"
                .to_string();
    });

    // 5. Wrong UA token order (Chrome after Safari) and missing Mobile Safari on mobile=true
    assert_rejected("ua_wrong_token_order_chrome_after_safari", win11(), &|p| {
        p.user_agent =
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Safari/537.36 Chrome/159.0.0.0"
                .to_string();
    });
    assert_rejected("ua_android_mobile_missing_mobile_safari", make_android_parts(), &|p| {
        p.user_agent =
            "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36"
                .to_string();
    });

    // 6. Non-ASCII emoji and C1 control characters in UA
    assert_rejected("ua_non_ascii_emoji_and_c1_control", win11(), &|p| {
        p.user_agent =
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36 \u{0085}🚀"
                .to_string();
    });
    assert_rejected("ua_c1_control_in_comment", win11(), &|p| {
        p.user_agent =
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64\u{0085}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36"
                .to_string();
    });

    // 7. Non-ASCII / C1 controls in HTTP header strings and SF GREASE brand
    assert_rejected("hdr_navigate_accept_non_ascii", win11(), &|p| {
        p.headers.navigate_accept = "text/html, 🚀".to_string();
    });
    assert_rejected("hdr_fetch_accept_c1_control", win11(), &|p| {
        p.headers.fetch_accept = "*/*\u{0085}".to_string();
    });
    assert!(matches!(
        generate_brand_version_list(159, Some("Evil🚀"), "159", BrandVersionType::MajorVersion),
        Err(BrowserError::PersonaCoherence(_))
    ));
    assert!(matches!(
        generate_brand_version_list(159, Some("Evil\u{0085}"), "159", BrandVersionType::MajorVersion),
        Err(BrowserError::PersonaCoherence(_))
    ));

    // 8a. Leading/trailing whitespace in accept_language and headers.*
    assert_rejected("hdr_accept_language_leading_space", win11(), &|p| {
        p.accept_language = " en-US ".to_string();
    });
    assert_rejected("hdr_accept_encoding_leading_space", win11(), &|p| {
        p.headers.accept_encoding = " gzip, deflate, br, zstd".to_string();
    });
    assert_rejected("hdr_navigate_priority_trailing_space", win11(), &|p| {
        p.headers.navigate_priority = "u=0, i ".to_string();
    });

    // 8b. Zero extension count in expected_ja4_prefix
    assert_rejected("ja4_zero_ext_count_t13d1500h2", win11(), &|p| {
        p.tls.expected_ja4_prefix = "t13d1500h2".to_string();
    });

    // 9. audit.live_reflector_url & audit.live_proxy_url validation
    for bad_reflector in [
        "",
        "   ",
        " https://tls.peet.ws/api/all",
        "https://tls.peet.ws/api/all ",
        "not a url\r\n",
        "https://tls.peet.ws/api/all\u{0085}",
        "ftp://tls.peet.ws/api/all",
        "socks5://127.0.0.1:1080",
        "http:",
    ] {
        let mut cfg = ClientConfig::default();
        cfg.audit.live_reflector_url = Some(bad_reflector.to_string());
        assert!(
            matches!(cfg.validate(), Err(BrowserError::Config(_))),
            "expected Config error for live_reflector_url '{bad_reflector:?}'"
        );
    }

    for ok_reflector in [
        "https://tls.peet.ws/api/all",
        "http://127.0.0.1:8443/reflect",
    ] {
        let mut cfg = ClientConfig::default();
        cfg.audit.live_reflector_url = Some(ok_reflector.to_string());
        assert!(
            cfg.validate().is_ok(),
            "expected valid live_reflector_url '{ok_reflector}'"
        );
    }

    for bad_proxy in [
        "",
        "   ",
        " http://127.0.0.1:8080",
        "http://127.0.0.1:8080 ",
        "not a proxy\r\n",
        "http://127.0.0.1:8080\u{0085}",
        "ftp://127.0.0.1:21",
        "socks4://127.0.0.1:1080",
        "socks5:",
    ] {
        let mut cfg = ClientConfig::default();
        cfg.audit.live_proxy_url = Some(bad_proxy.to_string());
        assert!(
            matches!(cfg.validate(), Err(BrowserError::Config(_))),
            "expected Config error for live_proxy_url '{bad_proxy:?}'"
        );
    }

    for ok_proxy in [
        "http://127.0.0.1:8080",
        "https://proxy.example.com:8443",
        "socks5://127.0.0.1:1080",
        "socks5h://127.0.0.1:1080",
    ] {
        let mut cfg = ClientConfig::default();
        cfg.audit.live_proxy_url = Some(ok_proxy.to_string());
        assert!(
            cfg.validate().is_ok(),
            "expected valid live_proxy_url '{ok_proxy}'"
        );
    }
}
