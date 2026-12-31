//! Windows IDM Automation API. https://www.internetdownloadmanager.com/support/idm_api.html
#![allow(clippy::too_many_arguments)] // Signatures fixed by the IDM COM ABI.
use crate::{model::Provider, providers};
use std::path::Path;
use windows::Win32::System::{
    Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED,
    },
    Variant::{VARIANT, VARIANT_0},
};
use windows_core::{interface, IUnknown, IUnknown_Vtbl, Ref, BSTR, GUID, HRESULT};

const IDM: GUID = GUID::from_u128(0xac746233_e9d3_49cd_862f_068f7b7ccca4);

// IDManTypeInfo.tlb inherits SendLinkToIDM before SendLinkToIDM2. Both VARIANT
// inputs are passed by value and the caller owns their contents.
#[interface("94d09862-1875-4fc9-b434-91cf25c840a1")]
unsafe trait ICIDMLinkTransmitter2: IUnknown {
    fn send_link_to_idm(
        &self,
        url: Ref<BSTR>,
        referer: Ref<BSTR>,
        cookies: Ref<BSTR>,
        data: Ref<BSTR>,
        user: Ref<BSTR>,
        password: Ref<BSTR>,
        directory: Ref<BSTR>,
        name: Ref<BSTR>,
        flags: i32,
    ) -> HRESULT;
    fn send_link_to_idm2(
        &self,
        url: Ref<BSTR>,
        referer: Ref<BSTR>,
        cookies: Ref<BSTR>,
        data: Ref<BSTR>,
        user: Ref<BSTR>,
        password: Ref<BSTR>,
        directory: Ref<BSTR>,
        name: Ref<BSTR>,
        flags: i32,
        user_agent: VARIANT_0,
        reserved: VARIANT_0,
    ) -> HRESULT;
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: constructed only after successful initialization on this worker.
        unsafe { CoUninitialize() }
    }
}

pub fn send(download: &providers::Download, directory: &Path, name: &str) -> Result<(), String> {
    providers::validate_download(Provider::Baidu, &download.url)?;
    // Keep the Baidu cookie jar in the app even if the gateway did not redirect.
    let referer = BSTR::from(
        download
            .headers
            .iter()
            .find_map(|h| h.strip_prefix("Referer: "))
            .unwrap_or_default(),
    );
    let empty = BSTR::new();
    let agent = VARIANT::from(download.user_agent.as_str());
    let directory = BSTR::from(directory.to_str().ok_or("下载路径无效")?);
    // SAFETY: all COM calls run on the same blocking worker. The transmitter
    // is released before the apartment, and borrowed arguments outlive the call.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(|_| "无法初始化 IDM 连接")?;
        let _apartment = Apartment;
        let transmitter: ICIDMLinkTransmitter2 = CoCreateInstance(&IDM, None, CLSCTX_LOCAL_SERVER)
            .map_err(|_| "无法连接 IDM，请确认已安装 Internet Download Manager 并启动过一次")?;
        transmitter
            .send_link_to_idm2(
                &BSTR::from(&download.url),
                &referer,
                &empty,
                &empty,
                &empty,
                &empty,
                &directory,
                &BSTR::from(name),
                0,
                agent.Anonymous.clone(),
                VARIANT_0::default(),
            )
            .ok()
            .map_err(|_| "IDM 未接收下载请求，请检查 IDM 后重试".into())
    }
}
