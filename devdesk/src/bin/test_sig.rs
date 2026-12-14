// 验证 ACS3-HMAC-SHA256 签名：固定输入 → 打印规范化请求和签名，
// 和 Node 侧独立算出的结果比对，确认算法实现一致。

#[path = "../http.rs"]
mod http;
#[path = "../auth.rs"]
mod auth;

fn main() {
    println!("{}", auth::debug_signature_preview());
}
