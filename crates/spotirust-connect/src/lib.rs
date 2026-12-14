//! `spotirust-connect`: Pure-`std` Spotify Connect Zeroconf (mDNS + `/zc` HTTP server)
//! and Spotify Jam collaborative session management for LG webOS TVs.

pub mod jam;
pub mod zeroconf;

pub use jam::{JamInviteResponder, JamManager, JamQueueEntry, MAX_JAM_GUESTS, MAX_JAM_QUEUE};
pub use zeroconf::{
    aes192_ecb_decrypt, aes192_ecb_encrypt, build_spotify_connect_announcement,
    decrypt_inner_credential, decrypt_zeroconf_blob, encrypt_inner_credential,
    encrypt_zeroconf_blob, extract_spotify_connect_service, parse_mdns_packet, pbkdf2_hmac_sha1,
    respond_to_mdns_query, ActiveConnectUser, ConnectEvent, DhKeyPair, DiscoveredConnectDevice,
    MdnsBroadcaster, MdnsPacket, MdnsQuestion, MdnsRecord, SpotifyCredential, ZeroconfConfig,
    ZeroconfServer, FIXED_IV, MDNS_MULTICAST_ADDR, MDNS_PORT, SERVICE_TYPE,
};
